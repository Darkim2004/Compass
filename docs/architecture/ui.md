# `ui/`: the launcher's page

The page keeps its logic out of the components: a pure state machine decides,
a small store runs what it asks for, and the components only draw.

- `bindings.ts` holds the payload types of the contract with Rust
  (`Appearance`, `Entry`, `SearchReply`, `ServiceProbe`, `ParseView`,
  `WindowView`, ...), generated from the Rust types and never edited by hand
  ([between page and Rust](compass-ui.md#between-page-and-rust)); `types.ts`
  re-exports them and imports types only, so the Node check scripts can load
  it. An `Entry` has the full `path` with backslashes (a drive root is
  `C:\`, its `name` `C:`), the Windows `attributes` bits (0x2 hidden, 0x4
  system) and `modified` in Unix seconds. `api.ts` wraps the commands and
  events with those types. Outside Tauri (plain `npm run dev` in a browser)
  every call fails and a warning is logged once. An event can arrive between a
  listener's detaching and the moment `listen` resolves (React StrictMode
  mounts twice in development), so a detached handler stays silent. The three
  actions (open, reveal, copy path) resolve once Rust has acted, and then
  hides the window.
- `search.ts` is the state machine: `step(state, event)` returns the new state
  and a list of effects, and imports nothing at run time. The *full text* is
  the chips and the input's text joined by spaces; Rust parses it and the
  *key* of its parse says what it plans (the request, the invalid value, the
  empty intersection, or nothing). It has five counters: the *revision*
  (raised every time the key changes), the *seq* (the number of one `search`
  call; only the latest is awaited), the parse number (only the latest parse
  is used), the *session* (raised every time the window is shown) and an
  *action epoch* (so that the failure of an old action is not shown against a
  newer query). The state is the chips, the text and caret, the full text,
  key and latest parse, the rows shown with the revision and text they answer
  (`shown`), the `failure` of the current revision (why it has no rows of its
  own: an invalid value or a failed search, with its status, code and message,
  and whether it is fatal), what is known of the service (`service`: `unknown`,
  `ok` or `down`, and for `down` the `fatal` condition's code and message),
  the `gate` (see below), the probe numbers (`lastProbe`, and `probing`
  while one is out), the selection, the request awaited, the deferred Enter
  and the action error.
  - Events: `input` (with the caret), `parsed`, `settle`, `reply`, `retry`,
    `shown`, `hidden`, `service` (the answer of a probe), `gate`, `retryNow`
    (the fatal screen's Retry or Enter), `move` (arrows, PgUp, PgDn),
    `hover`, `click`, `enter`, `openSelected` (the footer's Open), `reveal`,
    `copyPath`, `escape`, `tab`, `unchip`, `removeChip`, `actionFailed`,
    `copied` (a calculation's answer is on the clipboard),
    `optionsChanged` (the generation of the search options, below),
    `reparse` (the `currency` setting changed, below).
  - Effects: `parse` (text, number, settled), `search` (text, seq,
    settled), `probe` (seq), `startGate` (session, ms), `setView`, `open`,
    `reveal`, `copyPath` (path, epoch and the text of the search the row came
    from, for the history), `copyAnswer` (the answer's value and the epoch)
    and `hide`.
  - The window's view (issue #21), `viewOf(state)`: `alert` when the service
    is `down` and the `gate` is open, whatever is typed; else `results` when
    the key is not empty or an action error is held (a failed copy of an
    answer must show its row, not vanish in the bar-only window; typing
    clears it); else `bar`. The exported `step` appends a `setView`
    effect whenever an event changes the view; `store.ts` does not run it
    itself but decides the window's view from both machines (below), since
    the settings view covers whatever the search shows. The gate is closed by `shown`
    and by `hidden` and opened by a `gate` event for the current session,
    `ALERT_DELAY_MS` (200 ms) after `shown` (effect `startGate`): the bar
    paints first, and a service that answers within the delay never shows the
    screen. `shown` also finds out whether the service answers: it sends the
    rerun search, or a probe when the text plans no search.
  - Whether the service is down: a search reply with severity `fatal` (for a
    reply without a severity, the status `not_running` or `not_responding`)
    sets `service` to `down` and `fatal` to its code and message; an `ok`
    reply sets it `ok`, and so does a `failed` one with another severity (the
    service answered with an error). A probe's answer sets it the same way.
    `wantsProbe` is true while the window is visible, the service is `down`,
    the text plans no search and no probe is out; then `retryDelay` is
    `RETRY_MIN_MS` and the `retry` event sends a probe. A `retryNow` sends the
    search, or else a probe, at once, only on the fatal screen and with
    nothing outstanding. On the fatal screen Enter is `retryNow`, and the
    arrows, hover, clicks and actions do nothing.
  - Chips (issue #61): when a parse answers, each flag in the input that is
    neither a draft nor invalid and that white space typed before the caret
    follows becomes a chip, its `chip` text appended to the chips in the
    order typed and its span removed from the input; the caret moves with the
    text. So the flag being typed or edited stays text, and pasted flags are
    all chipped. `tab` puts a shown answer in the box (`shownAnswer`, below),
    else accepts the completion (`ghost`, shown only with the
    caret at the end) and chips the flag ending the text; with nothing to
    complete it chips that flag, or settles a draft at the end. `unchip`
    (Backspace at the start of the input) turns the last chip back into text
    with the caret after it; `removeChip` is a chip's ×. Esc clears the chips
    with the text.
  - Drafts: a parse whose key is unchanged (a draft added, white space)
    keeps the rows, which stay current, and sends nothing. While a draft with
    a problem stands, `settleDelay` asks for a pause of `SETTLE_MS` (800 ms);
    then the text is parsed again as settled, and its problem, if any, shows.
  - Plans that send nothing show at once: an invalid value is a `failure`
    with status `invalid` and code `query.invalid` (an error row, and the
    rows of the last valid query stay as stale rows); an empty intersection
    is an empty `ok` whose notes are shown as info rows over the muted "No
    matches" row.
  - Answers (issue #24): the parse's `answer` (computed in Rust, never on the
    page; only for a text with no flags, so it never meets a completion) is
    shown as the ghost while no parse is pending, wherever the caret is: it
    follows the whole text. The completion alone also needs the caret at
    the end, since it completes the word there (user decision 2026-12-20).
    `shownAnswer` is the answer while its ghost is visible, so Tab and the
    input's description act only on what the user sees; `tab` replaces the
    text with the answer's value, which lets a calculation go on. The file
    search runs as typed, and the Open key opens the selected row. A text
    ending in `=` with an answer plans `nothing` (a `calculation(view)`): no
    search, the bar-height window, and the Open key emits `copyAnswer` with
    a fresh `actionEpoch`; `store.ts` calls the `copy_text` command and
    dispatches `copied` or `actionFailed` with that epoch. The copies run one
    at a time, in the order of their effects (a `createSerial` of their own,
    not the settings' one), and a queued copy whose epoch is no longer the
    state's is skipped: the clipboard retries a busy clipboard, so two copies
    run side by side could write the older answer last. `copied` with the
    current epoch while the window is visible emits `hide`. `actionEpoch` is
    raised by every change of the full text and by `hidden` as well as by
    each action, so a copy that ends after the text changed or the window hid
    neither hides nor reports. A failed copy sets `actionError`. Open folder
    and Copy path have no target on a calculation. An Enter pressed while its
    parse is pending is a deferred Enter. A parse whose view is a
    calculation always resolves it: into the copy when it matches the
    revision and session and the view is not the alert, otherwise it is
    dropped, since the fatal screen wins over a calculation (the Open key
    retries there) and a later parse of the same text, with the same empty
    key, must not copy what nobody asked for.
  - Stale rows (issue #21): while the current revision has a non-fatal
    failure (an invalid value, or a search the service failed) and rows are
    held, `isStale` is true and `listedEntries` returns them, dimmed, with
    the selection cleared, so that an Enter meant for the text being fixed
    opens nothing. `move` and `hover` select them as usual, and then Enter,
    Ctrl+Enter and Ctrl+Shift+C (the keys in effect) act on the selection; a click opens the row
    clicked. A change of the key clears the failure, and the next reply
    replaces the rows.
  - `notices` lists the rows above the results: the action error, then the
    current revision's failure, as errors, then the parse's notes as info
    rows. `emptyMessage` is "No matches" when a reply has no rows and there
    is no failure. The `Shown` rows no longer carry a status or a message.
  - `actionTarget` is the entry the Open folder and Copy path keys (Ctrl+Enter and Ctrl+Shift+C by default) act on at once
    (none on the fatal screen, none while the rows are not current unless
    they are settled stale rows, and only a selected row): the footer's
    actions are enabled exactly when it is not null, and `openSelected`
    opens it and never defers, so a click acts on the row it was shown
    with, never on the top hit of a reply still to come.
  - Rules it enforces: a reply is used only if its `seq` is the one awaited,
    so a stale one is dropped; old rows stay while a newer query runs (no
    flicker), and a click on one opens it; Enter acts at once only on rows of
    the current revision, otherwise it is remembered as a *deferred Enter*,
    bound to the revision and the session, which fires when that reply comes
    (or when the parse answers with the same key) and
    is dropped by a changed text, Esc, hiding, moving the selection (a
    selection key counts even with nowhere to go: the user is choosing a row
    themselves), or a failed request. A reply (`ok`, `empty` or `failed`)
    consumes or clears it only when no parse is pending: while one is, the
    reply keeps it and opens nothing, so an Enter pressed after typing
    belongs to the parse that arrives, never to the top row of the text
    before (typing `a`, then `b`, and pressing Enter before the parse
    answered used to open the top row of `a`). A reply to a new revision selects the first row, while a
    refresh of the same revision (the rerun on show, the retry) keeps the
    selected entry by path and the scroll; Esc clears a non-empty text, then
    hides; `wantsRetry` says when the same query is sent again and
    `retryDelay` after how long ([the search flow](#the-search-flow)).
  - Options (issue #23): `limit`, `fuzzy` and `multi_word` are part of the request, so
    changing them makes the same text a different search. Rust raises a
    generation and sends `compass://options` (native, so a commit made as the
    window hid is not lost), and every reply carries the generation it ran
    with. `optionsChanged` with a newer generation remembers it, drops the
    reply in flight (`awaiting` cleared: the old answer is ignored by its
    `seq`) and, if there is text, parses it again with its key made different
    from the last, so that the parse counts as a changed key and the usual
    path raises the revision and searches. A reply whose generation is older
    than the latest seen is dropped, and the search is sent again (or, while a
    parse is out, left to it). A generation is taken once, and with nothing
    typed it is only remembered. The re-search happens while Settings is
    still open: the window stays as it is and the results are fresh when
    the user returns.
  - Currency (issue #206): `reparse` parses the text again and nothing
    else; the key, the revision, the reply in flight, the rows and the
    selection stay, so only the answer can change, and a changed key (an
    answer gained or lost by `100 usd in eur=`) goes the usual way. Its
    parse is marked `reparse`, and a parse of the same text that supersedes
    it (an `optionsChanged` saved with it) keeps the mark. While it is out,
    an Enter that waits for it is dropped, never redirected, when the parse
    changes what Enter does (copy an answer or open a row), and when a
    refresh of the same revision loses the selected row. A deferred Enter
    on an unchanged key opens the selected row, for any parse.
  - `scripts/check-search.ts` drives it through 64 scenarios under plain Node;
    its driver answers each parse as Rust parses plain text, or with the flags
    a scenario gives.
- `settings.ts` is the settings view's machine (issue #23), beside
  `search.ts` and alike in kind: `stepSettings(state, event)` returns the new
  state and effects, with no React, Tauri or DOM import, and
  `scripts/check-settings.ts` drives it through 51 scenarios under plain
  Node. It holds the state of the Index status page (`index`, below), which
  is a machine of its own. It holds no draft: Rust does ([the editor](compass-ui.md#rust-modules)),
  so ordering is decided natively, and the page draws the `SettingsView`
  each command returns.
  - State: the `page` (`null` while closed, then `main`, `general`,
    `search`, `index` or `updates`), the `direction` of the last move (`forward` or
    `back`) and `entered` (a counter raised by every page change, the key of
    the page's element and the signal that moves the focus), the `request`
    (the count of `open`s sent, the last being the one the page waits for), the `session` and
    `revision` of the last view taken and that `view`, the `selected`
    category of the main page, the `recording` of the hotkey, the
    `updates` status with the `updatesSeq` of the snapshot it came from, the
    `failure` of a command, and `signals` (`closed` and `entered`) for the
    components. The actions that have an answer keep it in a slot of their
    own: `check` (the Check now in flight or answered), `install`,
    `cleared` (Clear history) and `logs` (Open log folder's failure), each
    with the `visit` (`entered`) it was started in, an `id` from the one
    counter `actions` where the answer must be told from a later action's,
    and `pending`; `confirm` is Clear history's armed second click.
  - Events: `open` (with an optional `page`, which the update button uses
    to open on `updates`), `opened` (the first view) and `openFailed`,
    `view`, `failed`, `stale`, `navigate`, `back`, `move`, `hover`,
    `activate`, `edit`, `record`, `recordAnswer` (with the view Rust
    returned, or null), `chord`, `orphan`, `delivered`, `keys` (a snapshot),
    `recordKey`, `key`, `resetKey`, `hidden`, `updates`
    (a snapshot), `clearHistory` (with the page's clock, `now`),
    `confirmExpired`, `cleared`, `checkUpdates`, `checked`, `install`,
    `installed`, `openFile`, `openLogs`, `logsFailed` and `index` (an event
    of the Index status page). Effects: `open`
    (with its `request`, which its answer carries back; it also asks
    `updateStatus`), `edit`, `commit`, `close`, `record`, `setHotkey`,
    `taken`, `refreshView`, `startConfirm`, `clearHistory`, `checkUpdates`,
    `install`, `updateStatus`, `openFile`, `openLogs` and `index`. Every effect that has a
    session carries the one the page holds.
  - Sessions and revisions: a `view` is taken only if its session is the
    page's and its revision is above the one drawn, so a view that arrives
    late or from an older session is dropped. `stale` (Rust refused the
    session) changes nothing: the next `open` starts afresh. An `edit` before
    the session has arrived sends nothing. A `failed` command shows its message
    above the page until the next page or view and ends recording.
    `opened` is taken only for the last `request` while the view is open.
    Any other (Settings left or hidden before the session arrived, or opened
    again since) is answered with `close` for its session: Rust's `open` had
    already opened the editor, and left open it would hold back hand edits
    until the next hide. The `open`s and that `close` go through the one
    queue, so a newer `open` sent before it reaches Rust first, its session
    is the latest, and Rust ignores the `close`. `openFailed` shows its
    message only for the last `request` while the view is open.
  - Leaving: `back` from a sub-page sends `commit` and enters `main` (the
    transition is `back`, a page's edits are saved on leaving it); from `main`
    it closes the view (`signals.closed`) and sends `close` with the session
    (or, before the session has arrived, when it arrives), so that Rust ends the session
    as a hide does and a hand edit of the settings file applies again while
    the search is shown; the search machine's state was never touched.
    `back` while recording only ends the
    recording, so Esc cancels the recorder before it leaves the page.
    `hidden` closes the view at once and sends nothing: the window hid, and
    Rust has already committed (a hide always shows the search next time).
  - Recording is `off`, `starting` or `on`. `record` sets `starting` and asks
    Rust (`settings_record`), which answers whether it allows it; only then
    is it `on`, and until then a chord is not read, so a press that came before
    Rust had set the gate is never taken for the new hotkey. A `chord` while
    `on` ends recording and sends `setHotkey`. Each `record` that starts
    recording is an `attempt`, and an answer counts only for the attempt
    it answers, so the late answer of a cancelled attempt never turns on a
    later one. `delivered { recorded }` (a shortcut Windows delivered to
    the launcher while recording, as `compass://hotkey-recorded`'s
    `RecordedHotkey { session, attempt, hotkey }`) ends recording by sending
    that hotkey as the new one. It is taken only when its session and attempt
    are the page's and recording is `starting` or `on`, like `recordAnswer`,
    so a press queued for a cancelled attempt never sets a later attempt's
    hotkey. It carries the accepted hotkey (the shortcut in effect pressed
    while recording, which Windows delivers to the hotkey and not to the
    page): when the file names one that could not be registered and a
    fallback is in effect, choosing the fallback this way writes it to the
    file, and when they agree Rust writes nothing. It also carries the
    system chords Rust holds while recording ([the editor](compass-ui.md#rust-modules)):
    WebView2 never delivers the press of Alt+Space to the page, only its
    release, so Alt+Space and its combinations with Shift and Win are taken
    from Windows and not read by `readChord`. `readChord` names the key
    the way Windows will register it. Windows registers a hotkey by virtual
    key, which follows the layout (the key labelled A on AZERTY is `VK_A`,
    at the position `event.code` calls `KeyQ`), and the shortcut parser
    turns `A` into `VK_A`. So letters, digits and punctuation are read
    from the virtual key, `keyCode` in WebView2 (`virtualKeyName`: `VK_A`
    as `A`, `VK_OEM_1` as `Semicolon`, the inverse of global-hotkey's
    table), and the other keys, the same on every layout, from `code`
    (`keyName`: `F1` to `F24`, the arrows, `Space`, the numeric keypad and
    the like), never from `event.key`, which is the character typed. It
    needs at least one of Ctrl, Alt, Shift and Win with a key. Esc alone
    cancels, Backspace or Delete alone restores the default
    (`DEFAULT_HOTKEY`: `Alt+Space`, on Linux `Super+Alt+Space`), a modifier
    alone or a bare key is ignored. On Linux Delete removes the hotkey
    instead (`remove`, which sends an empty one), and the field shows None.
    WebKitGTK does not report Super: `platform.ts` holds what the launcher
    tells of it ([on Linux](compass-ui-linux.md#the-hotkey)).
    `hotkeyParts` turns the text into the keycaps' labels (`Super` shows as
    `Win`).
  - A combination another program holds (issue #155,
    [the editor](compass-ui.md#rust-modules)). While the hotkey field
    listens (from `starting` on), `HotkeyField` feeds a `Release` tracker
    (`startRelease`, `pressed`, `lifted`): the `code`s whose key-down it saw,
    the modifiers pressed since the modifier set was last empty, and whether
    one was released since. A key-up is a candidate, and `lifted` returns it
    as an `orphan { hotkey, virtualKey }`, only when all hold: its key-down
    was not seen while listening; `readChord` reads a hotkey from it (a
    modifier is held); every modifier held at the release went down while
    listening and none was released since the set was last empty; and its
    name and its virtual key agree (`virtualKeyOf`, the inverse of the
    naming tables, compared with the event's `keyCode`; with Num Lock off
    Numpad1 arrives as `code` Numpad1 and `keyCode` End, so it is not a
    candidate). The `orphan` event sends a `taken` effect with the session
    and the field being recorded, and does not end recording;
    Rust answers with a view carrying `refused`, or null, which changes
    nothing. A `delivered` press
    that arrives after an orphan still wins. Rust, not the page, rules out a
    key of a combination Compass holds.
  - The window's keys (issue #133, [the editor](compass-ui.md#rust-modules)).
    `SettingsState.keys` holds the `WindowKeys` snapshot (`keys` event: the
    highest `seq` wins; null until the first one, so before it, only at page
    load, no keycaps show and no key matches). `matchKey(keys, press)` finds
    the key whose virtual key (`keyCode`) and exact Ctrl, Alt and Shift
    equal the press's, and never matches with Win, during IME composition or
    with AltGr held (`KeyPress`: `keyCode`, the modifiers, `composing`,
    `altGraph`); it names the `KeyField` (`open_key`, `open_folder_key`,
    `copy_path_key`) or null. `windowKey(keys, field)` is one key.
    `keycaps(text)` splits a key's text into the keycaps' labels, short so
    that three long keys still fit the footer (Enter as `↵`, Shift as `⇧`,
    the arrows as arrows, punctuation as the character, `PgUp`, `PgDn`,
    `Del`, `Ins`, `Bksp`, `PrtSc`, the keypad as `Num 4`, `Num *` and so
    on, other parts as text) and `ariaShortcut(text)` writes
    it for `aria-keyshortcuts` (Ctrl as Control, `Up` as ArrowUp and so on,
    punctuation names as the character).
  - Recording a key row is the page's alone (`recordingKey`, the `KeyField`
    or null): `recordKey { field }` starts it (a page change, `back` and
    `hidden` end it; `back` while it is on ends only it, as for the hotkey),
    and nothing is asked of Rust, so Compass's own hotkey is not diverted.
    `key { text }` and `resetKey` end it and become an `edit` effect of that
    field, with the text recorded or the default (`DEFAULT_KEYS`; Backspace
    or Delete restore it). `readChord(chord, bare)` and `lifted(release,
    chord, bare)` take a `bare` mode for these rows: a key may stand alone
    (Enter, F5), and the key is named by its virtual key
    (`windowKeyName(keyCode)`, the names of `settings/keys.rs`) so that the
    page's idea of a key is Rust's (`keys.rs` still decides what is
    accepted). Esc cancels, as on the hotkey row. A refusal comes back as
    the view's `refused`; starting a key row's recording clears it in the
    page, as the start of the hotkey's recording does in Rust (Rust clears
    its own at the next edit or sync, so it does not come back). An orphan
    release on a key row is a `taken` effect for that row's field, answered
    like the hotkey's.
  - The feedback of rows and the update button are pure helpers over the
    state, so the scenarios cover them. `rowFeedback(state, field)` lists a
    row's `Feedback { tone, message }`: an error (the field's apply error,
    else "Not saved yet" while it is `unsaved`; the view's `refused` on the
    row of its own `field`, the hotkey's or a window key's; on the hotkey row
    also `hotkey_error`; on a key row the key's `taken` message while the row
    shows that key, that is, the key the snapshot judged is the one the view
    has), then a warning, each message once (recording a held default key
    makes the refusal and the taken message the same sentence). The tones are
    `success`, `info`, `warning` and `error`. `clearFeedback` is Clear
    history's "History cleared." or its error, `logsFeedback` the log
    folder's, each only for the visit that started it. `categoryError(state,
    page)` is true for a page with an error or an unsaved field (General
    also for `hotkey_error` and for a taken window key, user decision
    2026-12-13), never for a warning, `refused` or an update.
    `updateAvailable(status)` is the sentence ("Compass x.y.z is ready to
    install" or "... is available") for the update button, or null.
    `updateControl(state)` is the Updates row's one button and its lines:
    idle is "Check now" (with the check's `latest` outcome as a success line
    and a failure as an error); checking is that button busy with "Checking
    for updates"; downloading is busy with the info line "Downloading
    Compass x.y.z · 42%" and the percent for the bar (no percent while the
    size is unknown); ready is "Install and restart" with "Compass x.y.z is
    ready to install."; available is "Download update" (busy while its
    request is out; it opens the release page) with "Compass x.y.z is
    available." (user decision 2026-12-12: the version is said by the line,
    not the button);
    installing is busy with "Installing Compass x.y.z…". An install error
    is an error line.
  - Visits and answers. What an action reports belongs to the visit that
    started it: `check`, `install`'s error, `cleared` and `logs` carry the
    `entered` they were started in and are shown only while it is current,
    so leaving the page forgets them (`enter`, `back` from the main page and
    `hidden` clear them, and the answer of an action for a page that was
    left is dropped). A late `checked` is taken only for the current check
    `id`, and the button stays busy while that check is `pending`, whatever
    the published phase says (a newer check can start between the phase's
    `Idle` and the older answer). An `install` error that arrives while
    another page is shown is kept as unseen and shown on the next visit to
    Updates. Clear history takes two clicks: `clearHistory { now }` with no
    `confirm`, or one whose `until` has passed, arms it for `CONFIRM_MS`
    (3000 ms) and emits `startConfirm`, a timer in `store.ts` that only
    puts the label back (`confirmExpired`); a click with `now` before
    `until` sends `clearHistory` and disarms. The deadline decides, not the
    timer, so a delayed timer cannot stretch the window; `enter`, `hidden`
    and a view in which history is off disarm it.
  - Installing is exclusive from the click. `install` records `install: { id,
    pending }` and emits the effect once; while it is pending the machine
    ignores the events in `INERT_WHILE_INSTALLING` (`edit`, `record`,
    `chord`, `orphan`, `delivered`, `clearHistory`, `checkUpdates` and a
    second `install`), so nothing is accepted that the exit would lose. Its
    answer clears it: success, or the error of an installation that could not
    begin, which also emits `refreshView` (`settings_view`): the save the
    installation tried first may have left a field `unsaved`, and only a
    fresh view marks it. `hidden` clears it too, since the window has hidden
    for the setup.
  - `scripts/window/settings.mjs` drives the real window through DevTools:
    the gear, the height, the categories, edits saved on leaving a page,
    the hotkey recorder, Ctrl+, , Clear history's two clicks and Check
    now's outcome on its row, and Esc back to the search. It also checks that the
    mark stays one node and the surface still across opening and going back,
    that the results return with `page-back` (after they have collapsed and
    come back before Settings opened), the line between rows, the
    theme pill's intermediate frames, and that a hand edit of the file
    applies with Settings closed (the search shown) and not while it is open.
  - `scripts/window/festive.mjs [shots folder]` checks the Christmas look
    (issues #204, #248) in the real window; it needs a launcher started with
    `COMPASS_UI_TODAY` inside the season ([the development
    guide](../../DEVELOPMENT.md#checking-the-real-window-without-keystrokes)).
  - `scripts/window/index-status.mjs` checks the Index status page (issue
    #70) in the real window: the page, its count and facts, Esc, and the
    service stopped and back.
- `store.ts` holds both states, runs the effects of both machines through
  `api.ts` and owns the retry timer (armed with `retryDelay`, 1 to 30 s), the
  settle timer (armed once per parse that leaves a draft with a problem) and
  the gate timer (one per show). The state starts as a shown window, and a
  launcher started with `--hidden` gets no event to say otherwise, so
  `connect` asks once whether the window is visible and, if it is not and no
  `shown` has arrived (`session` is still 0), dispatches `hidden`; without it
  the Christmas lights and snow ran from login until the first show. The
  window's view is decided in one place,
  `windowView()`: `settings` while the settings view is open, otherwise
  the search's `viewOf`. The settings commands that change something
  (`settings_open`, `_edit`, `_commit`, `_close`, `_record`, `_taken`,
  `_set_hotkey`, and `install_update`; a key row's edit is a `_edit`) go
  through one queue (`createSerial`, in `settings.ts`): each is invoked
  once the one before has answered. Tauri runs commands concurrently, so
  without it a `commit` sent on Esc could reach the settings thread before
  the `edit` sent just before it and save the page without that edit, and
  two edits of a field could land in the wrong order; the installation
  goes behind them so that it finds the page's last edit already sent. The
  checks, `clear_history` and `open_log_folder` are plain calls whose
  answers come back as `checked`, `cleared` and `logsFailed`, each with the
  `id` or visit it was started with. `syncView` runs after every event of either machine
  and sends `set_view` only when that view differs from the last sent, so
  results arriving under Settings change nothing, and leaving it sends the
  search's current view. The `hidden` event goes to both machines, the
  `compass://options` event to the search, `compass://updates` (an
  `UpdateSnapshot`), `compass://hotkey-recorded` and `compass://keys` (a
  `WindowKeys`) to the settings; `subscribe` also asks `window_keys` once its
  listeners are registered, as it does `update_status`, and the `keys` event
  keeps the higher `seq`. A
  command of the settings
  that fails is a `failed` event, or `stale` when the message is `stale`
  (`api.STALE`). A `probe` command that fails outright is answered as
  `ok`, so that the probe is not left outstanding. A `parse`
  command that fails outright is answered as plain text, so that the search
  still reports what is wrong. Components read it with
  `useSyncExternalStore` and handlers call `dispatch`, so none closes over a
  stale state. A `search` command that fails outright becomes a `failed` reply
  so that the query is not left pending. `connect` attaches the shell's events
  (`subscribe` returns `{ detach, ready }`, `ready` resolving when every
  `listen` has registered), asks `update_status` once they have, so that no
  snapshot published before the page listened is lost, and tells Rust the
  size the page is in (after a reload, Rust may still hold the previous
  page's size).
- `App.tsx` handles the keys (Up, Down, PgUp, PgDn, the keys of Open, Open
  folder and Copy path, Ctrl+, (the comma key's virtual key, `VK_OEM_COMMA`
  188, with Ctrl alone, so on a layout where the comma is elsewhere it
  follows the comma key: it opens
  Settings from the search and from the fatal screen, with no machine
  change, since `open` already exists, and is ignored while Settings is open
  and on a key repeat), Esc, Tab, and Backspace with the caret at the start of the
  input while there are chips; the input's caret moves are reported too, and
  the `caret` signal puts the caret back after the text changed under it;
  typing while something else has the focus goes to the input). The window's
  three keys (issue #133) are matched on keydown, right after Ctrl+, and
  before the bar's own keys (arrows, Tab, Escape, Backspace), by `matchKey`
  over `keyPress(event)` (`ui/src/keyPress.ts`, the adapter from a DOM or
  React keyboard event to the machine's `KeyPress` and `Chord`: the virtual
  key `keyCode`, the exact Ctrl, Alt and Shift, never Win, never during IME
  composition, never with AltGr held). Measured natively on the test VM
  (2026-12-13, issue #133): the browser keys WebView2 knows (F5, Ctrl+R,
  Ctrl+F, Ctrl+P, Ctrl+W, Ctrl+Tab, Alt+Left, F7, F11 and 26 others) all
  reach the page, and its `preventDefault` stops them, so none is refused.
  On an AltGr layout (Italian, German), left Ctrl+Alt plus a key with an
  AltGr character arrives as that character with AltGraph set and neither
  Ctrl nor Alt, and is typed; Ctrl+Alt with any other key arrives as
  Ctrl+Alt and matches. The AltGr guard therefore costs no Ctrl+Alt key
  that Windows would deliver as one. The Open key dispatches the existing
  `enter` (so it still waits for a pending parse and retries on the fatal
  screen), Open folder `reveal` and Copy path `copyPath`; a key repeat does
  nothing. Plain Enter no longer opens once Open is remapped (it is only
  prevented). On a focused filter chip, and in the hidden-chips popover,
  plain Enter, Space, Delete and Backspace still remove the chip; a
  configured key pressed with a modifier passes through to its action instead
  (`SearchBar`'s `passes`). It applies the
  appearance given by the `appearance` command (asked once every listener is
  registered, because the event may fire before the page listens) and the
  `compass://appearance` event. `connect` in `store.ts` applies a snapshot
  only if its `seq` is above the last one applied (it starts at -1, so the
  first, 0, is taken), from the event and the command alike, so a command
  answer that arrives after a newer event never puts the older look back.
  It is a `data-theme` attribute when a theme is forced, a `data-season`
  attribute while a season is on (`christmas`; each is removed when not) and
  a `no-backdrop` class when there is no Acrylic, or no blur on
  [Linux](compass-ui-linux.md#the-blur-behind-the-bar), which makes the page paint
  a solid surface. The swap puts a `theme-swap` class on the root for one
  frame, which switches every transition off, since a theme chosen in
  Settings changes all the colours at once and each would otherwise fade.
  `App` also turns the state's counters into focus and scrolling.
  `App` renders one tree: the surface (`bg-tint`, never keyed or animated),
  a slot holding the `SearchBar` or, while the settings view is open
  (`isOpen`), the `SettingsHeader`, then `Logo` (always at the same child
  index, so its node is kept) and, after it, the Christmas decorations of
  the slot (`Festive.tsx`, below: `Snow` and `Lights` before the bar,
  `Hat` after the mark, each a sibling that leaves the nodes of the
  bar and of `Logo` as they are), then the body: `SettingsBody` or the search's
  results or alert. How those enter is one state, `arrival`, written by
  whichever happened last: the search's view changing (`come-back` when a view
  returns while still fading out) or Settings opening or closing (`page-back`
  once it closes). `collapse-out` keeps precedence. While the settings view is
  open the one key listener hands every
  key to `onSettingsKey`: Esc is `back` (it is consumed, so it never reaches
  the search's Esc), and on the main page the arrows move the selection and
  focus the row (Enter and a click are the focused button's own). Everything
  else is the focused control's: Tab and Shift+Tab move between controls,
  typing goes where the focus is (the search's rule that typing finds the
  input does not apply), and a recording hotkey field consumes every key,
  Alt+Space included, so the system menu does not open. Focus: on entering a
  page (`signals.entered`, and when the first view arrives) the selected
  category on the main page, else the page's first enabled control; on
  leaving the view (`signals.closed`) the search input; the footer's gear and
  the fatal screen's are not focus stops, as before. The search bar that
  comes back is mounted anew, and its results enter as a page does, from
  the left (`page-back`); the mark and the surface are not remounted.
- `indexPage.ts` is the Index status page's machine (issue #70), pure like the
  two above and driven with the texts and the needle below by
  `scripts/check-index.ts` under plain Node. `stepSettings` sends it `enter`
  and `leave` whenever the page becomes or stops being `index`, whatever the
  event was, and carries its other events and its effects.
  - One question is in flight at a time, across visits: `asking` holds its id
    and whether its answer is still `wanted`. Leaving the page and Pause clear
    that bit; the answer that comes anyway is dropped and only then, if the
    page is open and not paused, is the next one asked. So a page opened and
    closed many times never queues requests on a slow service.
  - After an answer that is indexing, down or failed, one wait of 2 s
    (`REFRESH_MS`) with an id asks again; a settled index is asked once per
    visit. Whatever is shown, chosen, opened or paused is forgotten on
    leaving.
  - Names and file systems (`drive_names`) are asked only when the set of
    drives and their states changes, never for a drive that is missing or a
    share; the old names stay until the new ones come, and an answer counts
    only for its visit and its set. On Linux every location is asked for
    (`hasFileSystem`), and a label stands before the whole path.
  - A `failed` answer keeps the last good one on the page, under the error; a
    service that is `down` clears it.
- `indexStatus.ts` turns an answer into what is shown, with the time passed in:
  the headline (down, then failed, indexing, incomplete, complete), the bar's
  segments, the facts of a drive, the problems grouped by code, and the text
  that Copy details copies. A known code has words of its own (`WORDS`) and
  an unknown one shows its message, each message on its own. Numbers and
  dates are in British English, like the rest of the window's text. The
  segments fill 640 px exactly: each is at least 26 px, or an equal share
  when so many do not fit, and the rest is shared by count.
- `needle.ts` moves the needle of the mark, with the clock and the random
  numbers passed in ([motion](#motion)).
- Components (`components/`): `Logo` (`Logo.tsx`) is the compass mark: an
  inlined SVG following the muted text colour, 24 px, absolutely positioned
  at the top left of the slot that holds the bar (`pointer-events-none`,
  `aria-hidden`). The needle's two halves are one group (`compass-needle`),
  which turns while `App` says it is `seeking`: the fatal screen is shown,
  Settings is closed and the window is visible. `LogoPlace` is the empty 24 px span that `SearchBar` and
  `SettingsHeader` leave for it, so their layouts are as they were with the
  icon inside them. `App` draws `Logo` once, after the bar's slot whichever
  bar is in it, so React keeps its node when the view changes.
  `Festive.tsx` (issues #204 and #248) draws the Christmas look, all of it
  `aria-hidden`, `pointer-events-none` and absolutely placed, so no shared
  size changes and the bar's and the footer's layouts are as they were:
  `Lights`, a wire with three swags and twelve bulbs at the top right of the
  slot; `Snow`, 28 flakes falling over the slot; `Hat`, a Santa hat on the
  mark's rim, a sibling of `Logo`; and `Snowman`, 24 by 30 px, in the footer's
  spacer (`snowman-room`, a container), hidden by an
  `@container (width < 32px)` rule so that it never takes the room of the
  buttons and keys. The lights and the hat are in the slot, so Settings and
  the fatal screen keep them. The bar and Logo come after the lights and the
  snow in the slot, so text and chips paint over both.
  The hat and the snowman are still drawings, shown by CSS. The lights and
  the snow run things, so `App` mounts them only while the applied
  snapshot's season is Christmas and forced colors are off: the rest of the
  year, or with the switch off, there are no timers or listeners at all.
  - `Snow` is mounted while the window is shown on the bare bar with an empty
    box (no text and no chips), outside Settings and without reduced motion.
    When that ends it fades out in 200 ms and unmounts (`SNOW_FADE_MS`), so
    no flake animates behind results. The flakes are CSS animations of
    `translate` and `opacity` only (`flake-fall`, `flake-sway`, and `spin` for
    the crystals), with random sizes and timings drawn at each mount and
    negative delays, so the bar starts already snowed on.
  - `Lights` renders the bulbs once; `playLights` (`lightShow.ts`) drives
    their opacity and rotation through the DOM, without React renders, while
    the window is shown, and its cleanup cancels every timer, frame and
    listener and leaves the bulbs dark, so the next show does not begin from
    a lit frame. It is keyed by the search state's `session`, so each show
    starts over: the bulbs come on 45 ms apart, then the patterns play, each
    for 14 s (`CYCLE` and `PATTERN_MS` in `festive.ts`, with the geometry and
    the swing). With reduced motion the bulbs are only set lit.
  - The pointer is read from `window` (the lights take no pointer events): a
    bulb within 13 px flares and is pushed, its two neighbours on each side
    follow 70 ms apart, and a damped swing runs on animation frames only
    until every bulb is at rest and cold.
  `SearchBar` is the 56 px bar: the place for the mark, the chips, and the input. The
  chips are a row of their own before the input, because spans drawn over an
  input lose the caret's place once they have padding: each is a 28 px
  squircle (`--spacing-chip`) with the name muted, the value in the text
  colour and a ×. The newest chips that fit in 40 % of the bar
  (`CHIP_SHARE`, measured on an invisible copy of every chip) are shown,
  always at least one, and the older ones collapse into a leading `+N` chip.
  `ChipPopover` lists them under it, each with its ×, on the window's solid
  surface (a non-modal `role="dialog"`, at most the window's height, then it
  scrolls with a thin thumb). A click on `+N` opens it with the focus left in
  the input. From the keyboard, ← at the start of the input moves the focus
  onto the chips, the newest first: `+N` and each chip's × are the stops,
  ← and → move between them (→ past the last returns to the input), Delete
  or Backspace removes a chip (the focus goes to the next newer one, or the
  input), and Enter, Space or ↓ on `+N` opens its list with the focus on the
  first ×, where ↑ and ↓ move, Delete, Backspace or Enter remove, and Esc or
  → go back to `+N`. These chip keys are plain keys: a window key pressed
  with a modifier on a focused chip, or in the list, goes to its action. Esc or Tab return to the input, as does typing, which
  keeps the key. A focused chip or `+N` has an inset ring in
  `--selection-edge` (at least 3:1 against the chip and the bar). Esc in the
  input closes an open list before the window's Esc; a click outside,
  editing the text or the window losing the focus also closes it. A newest
  chip wider than its room scrolls sideways, without a scrollbar, with a fade
  over the hidden edge (`--fade-start`, `--fade-end`). The input is named "Search files and apps" whatever the
  placeholder, and described by a visually hidden hint listing the chips and
  what Tab completes (`aria-autocomplete="both"`), or, while an answer is
  shown, "Tab puts 42 in the box." The ghost
  completion is a copy of the input's text, invisible, followed by the
  completion (or the answer's ghost, ` = 42`) in the faint colour, laid under
  the input in the same font, `aria-hidden`. `ResultList` is the
  plain DOM list, named "Results" (or "Results for “…”" while its rows are
  stale), with the muted row "No matches" before it, outside the listbox,
  which holds options only. `Notices` draws the
  messages above it (issue #21): compact tinted cards with the rows' margins
  and corner, 32 px for one line, not options of the listbox, so the arrows
  and Enter pass them by; an error card (the error colour on
  `--error-surface` with an `--error-border`, a circled "!") for a failed
  action, an invalid value or a service error, then an info card (the
  `--info` blue on `--info-surface` and `--info-border`, a circled "i") for
  each note of the parse. A long message wraps, and its text is selectable.
  The cards carry no live role: one visually hidden `role="status"` region
  in `App`, always present, says `announcement` (`search.ts`): the shown
  answer ("= 42"), the messages, then "No matches" or the count of current rows ("12 results",
  English plural rules); in the bar view it says the answer alone. `StaleCaption` is the muted line "Results for
  “…”" above stale rows; `ResultRow` draws a stale row one text token down
  (name muted, path and type faint) with its icon at 55 % opacity, unless
  selected, so its text keeps 4.5:1. `ResultRow` is a 40 px row; selected,
  it has the `--selection` tint at once, and a 3 by 16 px bar at its leading
  edge in `--selection-edge` (at least 3:1 against the row and the tint,
  which alone is 1.2-1.3:1; `Highlight` in high contrast mode, which drops
  the tint). The bar is one for the list (`SelectionBar` in `ResultList`),
  which travels to the selected row in 150 ms (`cubic-bezier(0.2, 0, 0, 1)`),
  for the arrows, the page keys and the pointer alike, so that the eye
  follows where the selection went; it jumps when the rows are replaced (a
  new answer, or the same rows refreshed) and when its row is out of view (the
  list then scrolls at once and carries the bar: sliding after that, it went
  back by the distance scrolled first), and appears in place when there was
  no selection. A row holds its icon, name
  (dimmed for hidden or system files, which also say `Hidden` or `System`
  beside the type, so they are not told by colour alone; applications and shortcuts are shown without `.exe`, `.lnk`,
  `.url` and `.appref-ms`, by `displayName` and `HIDDEN_EXTENSIONS` in
  `fileTypes.ts`, while paths, matching and actions keep the real name; what is
  [not Unicode](compass-core.md#names-that-are-not-unicode-nativers) in it shows as U+FFFD, by `shown`), the folder with a middle ellipsis (`paths.ts`) and the type
  label (`fileTypes.ts`, one editable table). A mouse move selects a row only
  against a known earlier position of the pointer, forgotten when the pointer
  leaves the window and when the window is shown (`pointer.ts`, for the
  categories of Settings too); otherwise a window that opened
  or grew under a still pointer selected the row beneath it. XWayland makes that
  certain: until the pointer first passes over an X11 window it reports one in the
  middle of the screen. `Footer` has the
  gear and the three actions (Open, Open folder, Copy path, each with the keys
  in effect in `Keycap`s, from `keycaps` of the snapshot, none before the
  first snapshot reaches the page; when the keys are too long for the
  width, the action labels are cut with an ellipsis and the keycaps stay
  whole, so all three actions and a red keycap stay visible, checked by
  `ui/scripts/window/keys.mjs`), and beside the gear the update button while an update
  is ready or available, and nothing else: no warning and no
  note (user decision, issue #21): the state of the index is said on
  Settings' Index status page only (user decision 2026-12-22, issue #70). The
  gear (`GearButton`, named "Settings") opens the settings view. The update
  button (`UpdateButton`, user decision 2026-12-12, which adds it to "the gear
  and the three actions only") is 28 px like the gear, grey, a Lucide
  `download` (user decision 2026-12-12, replacing `circle-arrow-up`), named
  and titled by `updateAvailable` ("Compass x.y.z is
  ready to install" or "... is available"); it is drawn only while that is
  not null, is not a focus stop, and sends `open` with `page: 'updates'`, so
  Settings opens on the Updates page, and `back` still goes to the main
  page and then the search. It is the one announcement of an update in the
  window, with no notification for an automatic find; the keyboard path is
  Ctrl+, and the arrows and Enter of the Settings pages. The
  actions are buttons (issue #145) that dispatch what their keys do (Open
  dispatches `openSelected`, which does not defer like Enter), name their
  shortcut (`aria-keyshortcuts`, from `ariaShortcut`, so it follows the
  key), and are disabled when `actionTarget` is
  null. A key that is taken (user decision 2026-12-13: the keycaps only, no
  notification and no row in the window) shows its `Keycap`s in red
  (`taken`), and its message is given to assistive technology through
  `aria-describedby` on the button; the reason is on the key's Settings
  row. A search in flight disables them for a frame or two at every
  keystroke, so their dimmed look (`.footer-action:disabled`) comes in only
  after 150 ms and goes at once. The gear and the actions share the hover
  tint and the press scale, never take the focus (`tabIndex` -1, and the
  results area keeps the focus in the input on mouse down), and their padding
  is taken from the footer's, so the labels keep their place: the last keycap
  ends 20 px from the right.
  `AlertView` is the fatal screen, in place of the results and the footer:
  a body of 216 px with a round badge holding an unplugged plug drawn in
  the error colour, the title "Search
  unavailable", a sentence chosen by the condition's code
  (`service.not_running`: "The Compass service isn't running. Start it with
  compass service start as administrator, then retry.";
  `service.not_responding`: "The Compass service isn't responding. Retry in
  a moment."; `service.refused`: "Compass doesn't trust the connection to
  its service."; on Linux the first one names sudo systemctl start compass; any other: "Compass couldn't connect to its service. Retry
  in a moment."), up to two lines and selectable, the service's own message
  as its tooltip, never shown otherwise, and a Retry button with the Open
  key's keycaps (Open retries there, as Enter did), which gives way under a press (scale 0.96, 150 ms): it stays on
  screen after the click. It is also shown for
  an empty query, once the gate has opened. The same gear is at its bottom
  left, 16 px from the left and 6 px from the bottom, with the update button
  beside it while there is one: the settings are the launcher's own and must
  work with the service down, and so must the update.
- Settings components (issue #23): the view is `SettingsHeader` in the bar's
  place and `SettingsBody` in place of what is below the bar, both drawn by
  `App` in the one tree; it has no footer (user decision). The window keeps
  the height of the results.
  - `SettingsHeader` is the bar's height (56 px): the 24 px place for the
    compass mark (`LogoPlace`, at 18 px padding, where the search bar leaves
    it too), a 1 by 20 px separator in
    `--edge` 12 px after it, the 28 px back button 6 px after that (a squircle
    with `--r` 6 px, the footer buttons' hover tint and press, a 16 px arrow;
    named "Back to search" or "Back to settings"; not a focus stop, since Esc
    does it), and the title 6 px after the button, 15 px semibold in the
    display font.
  - The main page is three category rows of 48 px, with the results' row
    margin, corner and selection tint: a 28 px outlined squircle (`--r` 7 px,
    the controls' 1 px `--control-border` box, no fill) holding a 16 px icon
    in `--text`, the title (14 px) over a one-line summary (12 px, faint,
    truncated), and a chevron. The icons are sliders (General), the magnifier
    (Search & history) and refresh arrows (Updates & about). They are
    monochrome like the controls (user decision 2026-12-11); the row tint
    alone shows the selection. Hover and focus select a row, as the arrows do
    (`hover`). Before the chevron a row may carry a 16 px red `circle-alert`
    when `categoryError` says so (user decisions 2026-12-12): an error that
    stops something set from being in effect (a field's apply error, an
    unsaved field, the configured hotkey's `hotkey_error` or a taken window
    key on General), never a warning or a refused attempt. An update marks no category (user
    decision 2026-12-12: the footer's update button already shows it). The
    row's accessible name then gets ", needs attention" (`sr-only`).
  - A sub-page is `SettingRow`s: at least 48 px high, the label (14 px) and
    an optional description (12 px, faint) on the left, the control on the
    right ending 20 px from the edge, where the keycaps of the footer end;
    each row's label and description have ids that the control names
    (`aria-labelledby`, `aria-describedby`). A hairline in `--border` separates
    consecutive rows (`.setting-row + .setting-row`), so each control is
    seen with its label; the row is inset by its margin (`mx-5`) rather than
    padded, so the line starts and ends with the text. There is none above
    the first row, and none before the Updates page's links. What a row has to
    say is feedback, user decisions 2026-12-12 (`FeedbackLines`, from
    `rowFeedback` and the other helpers of `settings.ts`, above): a 12 px
    line with a 14 px icon, one or more per row, errors first, each with a
    tone. The icon is 3 px below the top of the 18 px line, which puts its
    centre on the middle of the first line's capitals (10 px down in Segoe
    UI Variable at 12 px), not on the line box's. Success and info use the normal text colour and a grey icon
    (`circle-check`, `info`); warning is `--warning` with `triangle-alert`;
    error is `--error` with `circle-alert`. A warning or an error is
    `role="alert"`, the others `role="status"`. The error is the apply error
    of the field, or "Not saved yet" while its edit is `unsaved`; the hotkey
    row also shows `hotkey_error`, and each row the view's `refused` when it
    is its own, and a key row its key's taken message; a warning is what a
    field was applied with (the history's load problem). The
    file's `problem` and a failed command are error cards above the page
    (`Notices`): they belong to no row. General has the hotkey, three rows
    for the window's keys (Open, Open folder, Copy path, each described
    "Backspace restores <default>.", issue #133; user decision 2026-12-13:
    on General, under Hotkey), the theme, Seasonal decorations (issue #204;
    a switch, described "Christmas lights and snow from 22 to 28 December.",
    applied when the page is left like the other switches, with no live
    preview) and
    Start at login (only when the view says `installed`); its summary on the
    main page reads "Hotkey, shortcuts, theme, decorations, start at login"; the automatic
    checks' row is described "A minute after start, then daily." only when
    `installed`, and has no description otherwise; Search & history
    has Results per search (1 to 200), Typo tolerance, Words in any order,
    Currency conversion (issue #206), Windows settings (issue #28), Remember
    what you open and a Clear history button (its summary: "Results, typo
    tolerance, Windows settings, history"); Index status is a page of its own kind (below); Updates & about
    has the automatic checks, the Updates row, the version and a link that
    opens the settings file.
  - Index status (`IndexScreen.tsx`, issue #70; user decisions 2026-12-22) is
    640 px wide and has no setting. At the top the headline and a line under
    it, with the number of files and folders on the right, 40 px, in a block
    whose height does not change when the answer comes. Then the bar, 26 px,
    a segment per volume in four greys, 2 px apart, with a 3 px marker under
    the chosen one; the names of the volumes; a box with the facts of the
    chosen one in two columns and its problems, each opening in place on its
    paths; a second box for the problems of no volume; and a row with Copy
    details, Pause refresh (only while the page refreshes itself), Open log
    folder and whether the service answers, what came of the links under it.
    - Yellow (`--index-unread`) means only what cannot be read, and always
      comes with a warning icon and a word: a slice of 7 px at the end of a
      volume that is ready but incomplete, the whole segment of one that is
      unreadable or missing. A volume that is not indexed on purpose is an
      outline. The greys and the yellow are at least 3:1 on the surface in
      both themes.
    - A drive has the letter and its label; only one that is not indexed on
      purpose has its icon, Windows' own (Google Drive's), from the icon
      protocol. The path of a share or a link is cut in the names and given
      whole in the box.
    - The names are a `tablist` (one stop; the arrows, Home and End choose
      and focus); the segments are `aria-hidden` and a click on one focuses
      its tab. Focus starts on the headline, and moves to Copy details if
      Pause refresh goes while focused, and to the chosen volume, or the
      headline, if a focused volume goes. A `role="status"` line says the
      headline when it changes.
  - The Clear history button is `TextButton` with `tone="danger"` (a red
    box: `--error-surface` fill, `--error-border`, the error text colour,
    `--error-surface-strong` on hover), dimmed while history is off. The
    first click arms it and its label reads "Click again to clear" for 3 s;
    the second sends the clear and the button is busy until Rust answers;
    the row then says "History cleared." or the error, until the page is
    left.
  - The Updates row is one `TextButton` that follows `updateControl`: its
    label, whether it acts (check or install) or is busy, and its lines. A
    busy button keeps its width (the label stays, invisible, under a
    `Spinner`) with `aria-busy` and the busy text for a screen reader, and
    ignores clicks. While a download runs, a 2 px `ProgressBar` under the
    lines (`role="progressbar"`, named by the row's label, `aria-valuenow`
    the percent, not live) fills with the percent, or sweeps when the size is
    unknown. The row has no description: its lines are the status.
  - Controls (`controls.tsx`): `Switch` (a button with `role="switch"`, 32 by
    18 px; off a transparent track with a 1 px `--control-border` and a muted
    thumb, on the track in the text colour and a thumb in the solid surface's;
    forced colors use `ButtonText` and `Highlight`); `Segmented` (a
    `radiogroup`, 32 px high, `bg-chip` with 2 px padding, `--r` 9 px, three
    28 px segments of `--r` 7 px, 13 px; the selected one has the text
    colour and a pill under it, `--segment-pill`, with a 1 px transparent
    border for forced colors; the arrows move the choice and the focus
    follows); `Stepper` (32 px, a 1 px `--control-border` box, `--r` 9 px, a
    28 px minus and plus button and a centred 48 px `tabular-nums` input,
    `role="spinbutton"`: digits only, up to three, clamped to 1 to 200 on
    blur or Enter; the buttons and Up and Down step by 1, by 10 with Shift,
    without auto-repeat, from the number shown rather than the last one Rust
    confirmed, so two quick clicks count twice; while a value it sent is
    unanswered, the views that confirm earlier ones do not reset the number
    shown; the buttons are not focus
    stops); `HotkeyField` (absent on a Linux desktop that assigns the hotkey, whose
    keys are plain text there, `desktopHotkeyRow`; a
    32 px button, at least 168 px wide, the same box, the hotkey as `Keycap`s;
    clicking it starts recording, when its border takes the text colour and
    its content is "Press a shortcut"; it ends on blur; the keys are
    `settings.ts`'s, and its key-downs and key-ups feed the `Release`
    tracker that calls `onOrphan`; `bare` is the window keys' rows, where a
    key may stand alone, read by `readChord(chord, true)`; the events of
    `controls.tsx` become chords through `keyPress.ts`'s `chordOf`); `Keycap`
    takes `taken` and draws its label in the error colour (`text-error`); `TextButton` (the fatal screen's Retry
    style: 32 px, `bg-chip`, `--r` 11 px, 13 px; it also takes
    `tone="danger"` and `busy`, the text for a screen reader while a
    `Spinner` covers the label, which stays and keeps the width) and
    `LinkButton` (12 px, muted, underlined on
    hover). Every focusable control shows a 2 px outline in `--selection-edge`
    with `:focus-visible`. `FeedbackLines` draws the feedback of a row (and
    that of Index status' links, under them), `ProgressBar` the download's bar and
    `Spinner` the 14 px ring.
- Icons. `icons/` resolves a row's icon from the file name (`index.ts`): exact
  name, then extension (the longest compound first), then, for folders, the
  folder name, then the generic icon, from `material-icon-theme` (5.40.0).
  `scripts/gen-icons.ts` writes the lookup (`icons/manifest.json`, through the
  package's `generateManifest` and a table from extensions to the language ids
  the theme uses for most source files) and copies the SVGs it can return to
  `public/material-icons/`; both are generated and ignored by git, and
  `npm run dev`, `build` and `typecheck` run it first. Rows paint with the
  theme icon at once. For the extensions with icons of their own (`.exe .lnk
  .url .appref-ms .ico .msi .cpl .scr`) and drive roots, `nativeIcons.ts` and
  `visibility.ts` (an `IntersectionObserver` rooted at the list's scrolling
  element) ask the `icon://`
  scheme for the shell icon only when the row becomes visible, once per URL,
  and keep the theme icon if it fails. A shell icon that arrives after its
  row cross-fades over the theme icon in 150 ms (`RowIcon`, `.icon-swap`);
  one already loaded when the row appears shows at once.
  `scripts/check-icons.ts` checks the lookup and the labels.
- The interface's own icons (`components/icons.tsx`, issue #23) are Lucide's
  paths (the gear, the back arrow, the chevron, sliders, the magnifier,
  refresh arrows, minus and plus, and for the feedback `circle-check`,
  `info`, `triangle-alert`, `circle-alert` and the update button's
  `download`, its arrow grouped as `.download-arrow` to move on its own)
  inlined on its 24 px grid, as `Icon` draws
  them, not a dependency; `icons.LICENSE` beside it holds Lucide's ISC
  notice and the MIT one of Feather, which some of its icons derive from, and
  both licences require the notice to be kept. The
  stroke is `1.5 * 24 / size`, so it renders 1.5 px at any size, as the
  400-weight text does (2.25 on the 16 px grid), `round` caps and joins. The
  footer's gear is Lucide's too, replacing the hand-drawn one.
- `measure.ts` installs `window.__compass`, with `replay(texts)` (sets each
  text through the page's own change handler and times it to the paint of its
  reply) and `state()` (a snapshot: among others the `view`, `rows` as listed,
  `stale`, `emptyRow`, `notices`, `service` and `fatalCode`). The benchmark
  and the window scripts use it.
- `theme.css` defines the colour tokens (light, dark through
  `prefers-color-scheme`, and the explicit `data-theme` overrides), the fonts
  (Segoe UI Variable) and the sizes as Tailwind theme values. The sizes
  (`--spacing-bar`, `-row`, `-footer`, `-window`, `-alert`) are the numbers
  `layout.rs` sizes the window from (`--spacing-alert` is its
  `ALERT_BODY_HEIGHT`), and `ROW_HEIGHT` and `LIST_PADDING` in `App.tsx` and
  `ResultList.tsx` repeat the row's 40 px and the list's 8 px, so they change
  together. The page background is transparent so the backdrop shows through,
  with a translucent tint laid over it (`--surface-tint`; on Linux 80 % of
  `--surface-solid`, set under `own-corners`). `.squircle` takes `--r` as the plain
  radius and, where `corner-shape` exists, a radius 1.6 times larger, which
  a squircle needs to look as round; it is for inner elements (row
  highlight, gear, keycaps), the window's corner being the native one. The
  list has no native scrollbar (`.results-scroll`), which would take its width
  from the rows and move their right column as it appears: `useOverlayThumb` in
  `ResultList` draws a thumb over the rows' right margin, written to the DOM
  directly since scrolling renders nothing, and passes the wheel over it on
  to the list. The gear's centre, the bar's and the rows' icons, and the
  notice cards' icons share one column (30 px from the left; names and notice
  text start at 52 px), and the key hints end where the type labels do (20 px
  from the right). `Keycap` draws Enter and Shift, 7 by 7 px centred in a
  12 px box, because the fonts' arrows are of uneven size and height. The
  settings view added tokens, each set for light and dark, in the
  `prefers-color-scheme` block and in the explicit `data-theme` ones:
  `--control-border` (the box of a control that has no fill: switch off,
  stepper, hotkey field) and `--segment-pill`. The feedback added
  `--warning` (a desaturated amber: `rgba(122, 90, 30, 1)` light,
  `rgba(236, 196, 128, 1)` dark, for the text and icon of a warning),
  exposed to Tailwind as `text-warning`, and `--error-surface-strong` (the
  danger button's hover). The Christmas look added `--snow`, `--snow-edge`,
  `--wire`, the four bulb colours `--bulb-red`, `--bulb-gold`, `--bulb-green`
  and `--bulb-blue`, and `--twig`, set for light and dark in the same four
  blocks, and `--coal`, `--carrot` and `--scarf` once, since the snowman's
  hat, nose and scarf are the same in both. The bulbs and the falling snow
  added `--flake` (blue-grey on the light surface, where white would vanish),
  `--hat-edge` (an outline for the hat's white on the light surface),
  `--bulb-glow` and `--bulb-off` (the strength of the halo and of an unlit
  bulb). `.festive` is `display: none` unless
  `:root[data-season="christmas"]`. Under `forced-colors: active` every
  decoration is hidden.
- Motion (issue #69) is CSS in `theme.css`, with transitions for state that
  can change back and keyframes only for content that appears once (and,
  below, for the update arrow's hop and the busy marks). What is
  seen most often moves least: typing, the completion, chips, notices, stale
  rows, the row tint and hovers change at once. The content below the bar
  fades and drops in from it as the window grows (`expand-in`, 150 ms like
  the window, 6 px;
  the rarer fatal screen `alert-in`, 200 ms, 8 px). When the view goes back
  to the bar, `App` keeps drawing the last results or fatal screen (`Below`,
  inert) while they fade out (`collapse-out`, 150 ms) and the window's edge
  sweeps up over them, and drops them after `LEAVE_MS` (200 ms: the
  window's 150 ms, `DURATION` in `resize.rs`, and a little more); a view that comes
  back before that fades in again from where the fade had got to
  (`come-back`) rather than entering anew. The chip popover fades in and
  grows from 0.97 out of its `+N` chip (`popover-in`, 150 ms, the origin
  inline); closed, `SearchBar` keeps it, inert and without its id, while it
  fades out without shrinking (`popover-out`, 100 ms; kept for
  `POPOVER_LEAVE_MS`, 120 ms). The selection bar
  travels, the Retry button and the footer's buttons press and shell icons
  cross-fade, as above.
  The page has no opening motion of its own: each show of the window fades
  the whole window in, backdrop and shadow with the page, in 150 ms
  (issue #145, `fade.rs` in [the launcher](compass-ui.md#rust-modules)),
  and a hide plays Windows' own fade-out. A fade of the page alone was
  tried first and dropped: the Acrylic backdrop, shadow and corners are
  native, appeared at once, and showed grey before the contents.
  Under `prefers-reduced-motion` only fades remain: nothing moves or scales,
  the bar jumps and the window still fades in (the press scale stays, as brief
  feedback).
  The settings view (issue #23) follows the same rule: what is rare moves
  a little, what is repeated does not.
  - The gear turns 60 degrees on hover (`rotate`, 400 ms,
    `cubic-bezier(0.2, 0, 0, 1)`). It is a transition, so it turns back if the
    pointer leaves half way, and the gear has six teeth, so it lands on the
    same shape. The back arrow moves 2 px left on hover (150 ms ease-out).
    The update button's arrow hops on hover (user decision 2026-12-12): it
    dips 2 px into the tray and comes back (`arrow-hop`, 400 ms, ease-in-out
    on each 200 ms half, `translate: 0 3px` at the middle, in the icon's 24-unit
    grid, which is 2 px at 16 px). A keyframe rather than a transition: it is
    a gesture, played once each time the pointer enters, that ends where it
    began; a pointer that leaves half way drops it back at once, by at most
    2 px. All three only where `hover: hover`.
  - A page enters with a fade and 8 px of travel (200 ms ease-out): a
    category page from the right (`page-forward`, from +8 px), the main page
    on the way back from the left (`page-back`, from -8 px). The page it
    replaces is removed at once: keyframes are for content that appears once.
    Opening Settings from the fatal screen also changes the window's height
    (272 to 432 px, 150 ms, `resize.rs`) as the page enters.
  - Search and Settings change the way Settings' pages do (user decision
    2026-12-11): the window's surface (`bg-tint`) is never keyed or animated,
    and the compass mark (`Logo`) is drawn once and never remounted or moved
    between them, so neither flashes. The part of the bar right of the mark
    swaps at once, as the title does between Settings' pages; the body
    slides in from the right (`page-forward`) when Settings opens, and on the
    way back the search's results or alert enter from the left (`page-back`,
    in place of `expand-in` and `alert-in`; see `arrival` in `App.tsx`).
    Going back to the bare bar (only from the fatal screen's gear, with the
    service back meanwhile) drops the settings body at once while the window
    collapses; it is not kept fading under the edge.
  - The switch's thumb travels 14 px (150 ms, `cubic-bezier(0.2, 0, 0, 1)`) and
    its track changes colour (150 ms ease-out); the segmented control's pill
    slides (`translate`, 200 ms, the same curve); the hotkey recorder has a
    static cue only (the border and the text). The buttons press to 0.96.
  - Changing the theme switches all transitions off for the frame it is
    applied in (`theme-swap`, `applyAppearance`), except the segmented
    control's pill (`.segmented-pill`): a theme is previewed at once, so the
    swap would otherwise land in the frame where the pill's `translate`
    changes and it would jump. The pill transitions only `translate`, so its
    colour still changes at once.
  - The Christmas look is the one exception to it, for a week a year and with
    a switch (user decisions 2026-12-23, issue #248, replacing lights that
    came on once and snow that only lay): the lights keep changing, slowly,
    and snow falls, but only over an empty bar, so nothing falls while a
    query is typed. The snow fades in over 500 ms (`fade-in`) and out over
    200 ms; the lights cross-fade between levels with `opacity` transitions
    (380 to 800 ms, set per pattern, 80 ms for a flare).
  - A busy button's `Spinner` is a 14 px ring turning once in 800 ms, linear
    (`spin`, an endless rotation: it shows that work is going on, not a
    state that changes back). A download's `ProgressBar` fills with the
    percent over 150 ms ease-out (`width`), and when the size is unknown its
    30 % fill sweeps across the track in 1200 ms (`progress-sweep`, ease in
    and out, endless).
  - The needle of the mark, on the fatal screen, turns at random for as long as
    the screen is up (issue #70): each turn is 50 to 420 degrees either way in
    0.6 to 2.2 s, a third of them followed by a short rest, one timer at a
    time. Once the service answers, or Settings covers the screen, it goes
    back to where it is drawn, by the short way, in 700 ms. A transition on
    `rotate` with its duration set for each turn, not a keyframe, since it can
    be called back half way.
  - Index status: the bar and its marker uncover from the left once
    (`uncover`, a `clip-path`, 500 ms), when the first answer comes; the
    marker goes to the volume chosen in 150 ms; a volume being indexed has a
    faint light crossing it every 2.4 s, linear, for as long as it is being
    indexed (`sheen`).
  - The needle and the light last more than 5 s with no control of their own to
    stop them, which WCAG 2.2.2 asks for. That is a user decision
    (2026-12-22): reduced motion stops both, at once even if it is switched on
    meanwhile. Pause refresh stops the questions, not the light.
  - Reduced motion: the needle stays where it is drawn, the bar of Index status
    fades in, its marker jumps and its light is not drawn; the pages only fade
    (`fade-in`), the gear, the back
    arrow and the update arrow do not move, and the thumb and the pill jump; the progress width does not
    animate, and the spinner and the unknown-size bar do not move but pulse
    in opacity only (`pulse`, 1200 ms, to 35 %); the bulbs do not play and
    are simply lit.

## The search flow

1. Every change of the input is an `input` event. If the full text changed,
   the state machine emits a `parse` effect, and the `parse` command answers
   it at once (a few milliseconds; up to 100 ms more the first time a folder
   is listed for `:in`). A text of white space only is not parsed: it plans
   nothing. When the parse answers, finished flags become chips, and if its
   key changed the revision is raised and the plan is taken into effect: a
   search emits a `search` effect with the next `seq`; an invalid value
   shows its error row at once, over the rows of the last valid query; an
   empty intersection shows its notes over a "No matches" row; nothing to
   search for collapses the window to the bar (unless the fatal screen is
   up) and forgets the request outstanding, so its reply cannot bring rows
   back. An unchanged key (a draft flag added, white space)
   keeps the rows and sends nothing. There is no debounce.
2. `search.rs` has one worker thread and two slots of one, one for a search
   and one for a probe. The command stores the job in its slot and returns,
   replacing a job of its kind still waiting; the worker takes the search if
   there is one, else the probe, runs it and emits `compass://results` or
   `compass://service`. So at most one request is with the service and one
   search and one probe wait, and the newest wins: with a healthy service an
   old query delays the newest by at most one search, and with a
   misbehaving one by at most the deadline. A request overtaken while
   waiting is never run or answered, and a probe never goes ahead of a
   search.
3. The worker parses the text again (`run`; the parser has validated the
   request as the service would) and sends it with `request_with_timeout` and a total deadline of 2 s, connection
   wait included (see [IPC](compass-service/ipc.md)). The outcome is told apart by the error's type,
   never its text (`compass_service::unreachable`, issue #20): a spent
   deadline (the client's `NoReply` context, or a timed-out I/O error) is
   `not_responding`; a missing pipe is `not_running`; a pipe whose owner the
   client refuses is `failed` with code `service.refused`; the service's own
   error or any other failure is `failed` with `service.error`; a local
   validation failure is `invalid` (`query.invalid`); no query is `empty`.
   Every failure carries the `severity` and `code` of [§5.1](../ARCHITECTURE.md#51-conditions) (fatal for the
   three unreachable cases, error otherwise) next to its `message`. A reply
   that completes is `ok`, with the service's `complete` flag, warnings and
   conditions (legacy ones from an older service). The worker logs each
   change of whether the service answers (`ServiceLog`), never a query.
   A probe takes the same path with `Request::Status`: an error of an
   unreachable type is `down` with severity `fatal` and the same three
   codes, and any other result, a reply of the service included, is `ok`.
   **Apps (issue #16).** An `ok` reply is merged with the application
   catalog (`merge`, `catalog/`) when the plan keeps apps (`shows_apps`,
   [the launcher's Rust modules](compass-ui.md#rust-modules): not for filters an app cannot pass, nor when the query asks for
   files, a wildcard or a name with an extension such as `notepad.exe` or
   `report.pdf`; `python 3.14` is not one). Without the service nothing
   answers, apps included: the failure stands and the page shows the fatal
   screen (user decision on issue #21, which replaced the earlier one that
   matching apps answer alone).
   - **Scoring:** every row and every app is scored with `compass_core::Scorer`,
     the ranking of the index from a path's text. An app scores as its
     Start Menu shortcut would
     (`C:\ProgramData\Microsoft\Windows\Start Menu\Programs\<name>.lnk`) by
     its name or any of its keys. When neither matches, each word of a
     longer name is tried alone, so a typo in one word finds the app
     (`chorme` for "Google Chrome"). Such a word can match only by a typo:
     a word containing the query would make the name contain it. It also
     scores at least as well as any of its duplicates among the rows: `wt`
     (an alias) gives Terminal. A query of several words scores the name
     word by word, as the index does (`code visual` finds Visual Studio
     Code); the `.lnk` of that shortcut name is text like any other, so
     `firefox lnk` finds a catalog-only Firefox (inherited, pinned by a
     test).
   - **Initials (issue #191):** each name and key is also scored with
     `Scorer::score_initials`, and the app keeps the better of the two
     scores, so `vsc`, `gc` and `vscode` find it. Each name is judged on its
     own: one that holds the query as typed is not abbreviated, though
     another name of the same app may be. The rule and the ranks are in
     [ranking](compass-core.md#search).
   - **Opened items (issue #65):** the merge also runs, with an empty
     catalog when apps are not shown, whenever the history of opened items
     lifts something for this query. `run` takes the published snapshot of
     that history ([`opened.rs`](compass-ui.md#rust-modules)) and weighs each
     item for the plain query: its uses, and its picks (the times it was
     chosen after typing letters: the same letters count fully, a longer
     query starting with them 0.6, a shorter one they start with 0.4, each
     faded by `frecency::score`). Its lift is
     `min(150 × ln(1 + uses), 400)` plus
     `min(3750 × ln(1 + picks), 3 × CLASS_STEP)`: one fresh pick with the
     same letters is 2,599, a class and a little more, so Photoshop chosen
     after typing `ph` comes before Phone Link, which matches by its start;
     three are 5,199, and a single pick 30 days old 1,520. The use part
     stays below `MIN_CLASS_GAP` (asserted at compile time), so uses only
     reorder close matches and never pass a better match class (user
     decisions 2026-12-19). A lift is added to an item's score in the merge
     only, never in the service, whose pruning and tiers stay as they are.
   - **Recovery:** every remembered path with a lift is named in the
     request's `also`, highest lift first, within 1 MiB of JSON
     (`ALSO_BUDGET`; none when the typed text is over 256 KiB, so the
     request stays under the pipe's 4 MiB), and the service reports those
     its index holds and the request admits
     ([the search](compass-core.md#search)). They join the rows as
     candidates, deduplicated by path identity and scored on their own: the
     clamp that keeps the service's order applies to its ranked rows only,
     since a supplement scored after them would otherwise take a lower
     row's score. Every lifted item is then a candidate (every catalog app,
     every lifted path the request admits) and lifts only raise, so the
     merged top `limit` is exact, up to ties and given the same base scores
     (the launcher's recency bonus can differ from the service's by a
     point): an item with no lift that belongs in it
     has at most `limit − 1` items above it in the merged order, and every
     item above it in the service's order is still above it, so it was in
     the service's own top `limit`. The launcher reads nothing from disk for
     this: a stalled drive cannot hold a search back, and a path the index
     no longer covers, or the request does not admit, is not shown.
     Candidates are what the published index and catalog hold, so a deleted
     file or an uninstalled app leaves the results once those reflect it;
     its record stays until the caps or Clear history remove it. Known
     limits: paths past the budget are not recovered; an app matched only
     through a duplicate among the rows is no candidate when that row is
     outside the service's top `limit`; when several rows map to one app,
     fewer than `limit` rows may remain; a row replaced by its verified app
     shows with the app's own history only, since an app and a file are
     separate items (a pick of `Code.exe` in `cod :type exe` does not lift
     the Visual Studio Code app row).
   - **Order:** a row that verifiably is an app shown is dropped, and the app
     takes its place. The list is sorted by lifted score; an app comes before
     a row with the same score, and rows of the same score keep the service's
     order, the supplement after them. The list is cut to `limit`.
   - **Windows settings (issue #28):** settings compete in the same merge when
     the plan keeps them (`settings` in `Plan::Search`: apps are shown and
     no kind but `any` is asked for) and the `windows_settings` switch is on;
     how they are read and ranked is in
     [the launcher's Rust modules](compass-ui.md#rust-modules). At the same
     score the order is app, page, Control Panel tool, file, single setting or
     task. Their lift comes from
     `Item::Setting`, never named in `also`. A row has the path
     `settings:<id>`, the name that matched and
     `setting: { page, symbol, own_font }`: `ResultRow` shows the page in the
     place of the folder and draws the symbol as text, hidden from assistive
     technology, in the row's icon box; the type is "Windows setting". A null
     `symbol` is a Control Panel row (issue #232): it has the Shell's icon,
     asked for as an app's, and the type "Control Panel".
     "Open folder" and "Copy path" answer with a sentence.
   - **App rows:** an app row has `app: true`, the path
     `shell:AppsFolder\<launch name>` and the display name. Its icon comes
     from that shell item, and Enter starts it through the Shell's app list
     (`actions::is_app` routes it).
     "Open folder" and "Copy path" act on a desktop app's program; for a
     packaged app, "Open folder" says it has no folder to show and "Copy
     path" copies the `shell:AppsFolder` path. A "Show alternatives" action
     for the rows an app replaced was dropped (user decision, 2026-11-15).

   Typing cost nothing measurable: keystroke-to-paint stays at the next frame
   (p50 13 ms, p95 14.5 ms on the fixture).
4. The page uses a reply only if its `seq` is the one awaited. An `ok` reply
   becomes the rows shown (and "No matches" when empty) and marks the
   service `ok`. Any other status leaves the rows as they are, as stale rows
   when the failure is not fatal, records the failure for the revision, and
   clears the selection and a deferred Enter (when no parse is pending). A fatal failure (by severity,
   or by status for a reply without one) marks the service `down`, and with
   the gate open the window shows the fatal screen; any other failure is an
   error row above the stale rows, and a `failed` reply also marks the
   service `ok`, since it answered.
5. **Retry.** `wantsRetry` is true when the window is visible, the text
   plans a search, nothing is outstanding, and the current revision either
   failed (any failure but an invalid value) or its rows are incomplete. The
   store then arms a timer for `retryDelay`, started from the reply and
   not on a fixed beat, so a request that took its whole deadline is not
   overtaken by the next one. The retry sends the same query under a new
   `seq`, keeping the revision, so it is a refresh: the selection follows its
   entry by path. It stops when a complete reply arrives or the window is
   hidden. When the service is `down` and the text plans no search
   (`wantsProbe`), the same timer, at one second, sends a probe instead, so
   that the fatal screen leaves once the service answers, whatever is typed.
   **Backoff (issue #5).** The delay is one second while the answer is
   expected to change: the reply is `indexing` (a scan, the cache load or the
   replay) or the service could not be reached. An
   incomplete reply that is not indexing has a lasting gap, such as a folder
   the host may not read; each refresh that answers exactly as the one before
   (same rows in the same order, same warnings) doubles the delay, 1, 2, 4,
   8, 16 and then 30 s (`RETRY_MAX_MS`). Any change, a query change and
   showing the window start over from one second (the rerun on show is that
   first fast refresh). Without the backoff a window left open on a query
   made the service run a full search every second.
6. **Rerun on show.** `compass://shown` raises the session, closes the gate
   and starts it (`ALERT_DELAY_MS`), and, if the query is not empty, sends
   it again (a refresh, with the same selection rules), so a reopened window
   does not show rows from before the files changed; with nothing to search
   it sends a probe instead. `show` sizes the window for its previous view
   first, so a kept query does not appear clipped; a window that was on the
   fatal screen goes back to the bar (or the results) at once and shows the
   screen again after the gate if the service is still down, so a service
   that answers never flashes it.

The search does not report that the index is incomplete or still being built:
the footer no longer shows the reply's warnings (an incomplete reply can also
mean a lasting access, watcher or persistence problem, not only a scan under
way), and the conditions the reply carries ([§5.1](../ARCHITECTURE.md#51-conditions)) are not shown.
Settings' Index status page asks for a status of its own and shows them there.

A row is dragged out of the window by its press: `drag.ts` (pure) numbers
each press, turns it into a drag once the pointer is more than 8 px from it
with the button held, and then swallows the click. `ResultList` feeds it from
listeners on the window, since a fast pointer leaves the row before its first
move, and calls `drag_cancel` when a press that became a drag is released,
followed by another, or the window blurs. The search machine takes the path
only while it is a listed file or folder row (`canDrag`), then asks the host
([`drag.rs`](compass-ui.md#rust-modules)). The Escape that cancels a drag
reaches the page too, so while a drag is in flight the machine spends the next
Escape on it (and ignores that key's repeats) instead of clearing the box. The
drag stops being in flight when the host answers, the page sees the release, or
the window is shown or hidden.

The Rust side is [compass-ui.md](compass-ui.md). Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
