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
    `copyPath`, `escape`, `tab`, `unchip`, `removeChip`, `actionFailed`.
  - Effects: `parse` (text, number, settled), `search` (text, seq,
    settled), `probe` (seq), `startGate` (session, ms), `setView`, `open`,
    `reveal`, `copyPath` (path, epoch and the text of the search the row came
    from, for the history) and `hide`.
  - The window's view (issue #21), `viewOf(state)`: `alert` when the service
    is `down` and the `gate` is open, whatever is typed; else `results` when
    the key is not empty; else `bar`. The exported `step` appends a `setView`
    effect whenever an event changes the view. The gate is closed by `shown`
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
    all chipped. `tab` accepts the completion (`ghost`, shown only with the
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
  - Stale rows (issue #21): while the current revision has a non-fatal
    failure (an invalid value, or a search the service failed) and rows are
    held, `isStale` is true and `listedEntries` returns them, dimmed, with
    the selection cleared, so that an Enter meant for the text being fixed
    opens nothing. `move` and `hover` select them as usual, and then Enter,
    Ctrl+Enter and Ctrl+Shift+C act on the selection; a click opens the row
    clicked. A change of the key clears the failure, and the next reply
    replaces the rows.
  - `notices` lists the rows above the results: the action error, then the
    current revision's failure, as errors, then the parse's notes as info
    rows. `emptyMessage` is "No matches" when a reply has no rows and there
    is no failure. The `Shown` rows no longer carry a status or a message.
  - `actionTarget` is the entry Ctrl+Enter and Ctrl+Shift+C act on at once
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
    themselves), or a failed request; a reply to a new revision selects the first row, while a
    refresh of the same revision (the rerun on show, the retry) keeps the
    selected entry by path and the scroll; Esc clears a non-empty text, then
    hides; `wantsRetry` says when the same query is sent again and
    `retryDelay` after how long ([the search flow](#the-search-flow)).
  - `scripts/check-search.ts` drives it through 50 scenarios under plain Node;
    its driver answers each parse as Rust parses plain text, or with the flags
    a scenario gives.
- `store.ts` holds the one state, runs the effects through `api.ts` and owns
  the retry timer (armed with `retryDelay`, 1 to 30 s), the settle timer
  (armed once per parse that leaves a draft with a problem) and the gate
  timer (one per show). A `probe` command that fails outright is answered as
  `ok`, so that the probe is not left outstanding. A `parse`
  command that fails outright is answered as plain text, so that the search
  still reports what is wrong. Components read it with
  `useSyncExternalStore` and handlers call `dispatch`, so none closes over a
  stale state. A `search` command that fails outright becomes a `failed` reply
  so that the query is not left pending. `connect` attaches the shell's events
  and tells Rust the size the page is in (after a reload, Rust may still hold
  the previous page's size).
- `App.tsx` handles the keys (Up, Down, PgUp, PgDn, Enter, Ctrl+Enter,
  Ctrl+Shift+C, Esc, Tab, and Backspace with the caret at the start of the
  input while there are chips; the input's caret moves are reported too, and
  the `caret` signal puts the caret back after the text changed under it;
  typing while something else has the focus goes to the input), applies the
  appearance given by the `appearance` command (called at start, because the
  event may fire before the page listens) and the `compass://appearance` event
  (a `data-theme` attribute when a theme is forced, and a `no-backdrop` class
  when there is no Acrylic, which makes the page paint a solid surface), and
  turns the state's counters into focus and scrolling.
- Components (`components/`): `SearchBar` is the 56 px bar: the compass icon
  (inlined SVG following the text colour), the chips, and the input. The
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
  → go back to `+N`. Esc or Tab return to the input, as does typing, which
  keeps the key. A focused chip or `+N` has an inset ring in
  `--selection-edge` (at least 3:1 against the chip and the bar). Esc in the
  input closes an open list before the window's Esc; a click outside,
  editing the text or the window losing the focus also closes it. A newest
  chip wider than its room scrolls sideways, without a scrollbar, with a fade
  over the hidden edge (`--fade-start`, `--fade-end`). The input is named "Search files and apps" whatever the
  placeholder, and described by a visually hidden hint listing the chips and
  what Tab completes (`aria-autocomplete="both"`). The ghost
  completion is a copy of the input's text, invisible, followed by the
  completion in the faint colour, laid under the input in the same font. `ResultList` is the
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
  in `App`, always present, says `announcement` (`search.ts`): the
  messages, then "No matches" or the count of current rows ("12 results",
  English plural rules). `StaleCaption` is the muted line "Results for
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
  `fileTypes.ts`, while paths, matching and actions keep the real name), the folder with a middle ellipsis (`paths.ts`) and the type
  label (`fileTypes.ts`, one editable table). A mouse move selects a row only
  against a known earlier position of the pointer, forgotten when the pointer
  leaves the window and when the window is shown; otherwise a window that opened
  or grew under a still pointer selected the row beneath it. `Footer` has the
  gear and the three actions (Open, Open folder, Copy path, each with its
  keys in `Keycap`s) and nothing else: no warning and no
  note (user decision, issue #21), so nothing in the window says that the
  index is incomplete or still indexing until the Details view (#70). The
  actions are buttons (issue #145) that dispatch what their keys do (Open
  dispatches `openSelected`, which does not defer like Enter), name their
  shortcut (`aria-keyshortcuts`), and are disabled when `actionTarget` is
  null. A search in flight disables them for a frame or two at every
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
  its service."; any other: "Compass couldn't connect to its service. Retry
  in a moment."), up to two lines and selectable, the service's own message
  as its tooltip, never shown otherwise, and a Retry button with the Enter
  keycap, which gives way under a press (scale 0.96, 150 ms): it stays on
  screen after the click. It is also shown for
  an empty query, once the gate has opened.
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
  with a translucent tint laid over it. `.squircle` takes `--r` as the plain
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
  12 px box, because the fonts' arrows are of uneven size and height.
- Motion (issue #69) is CSS in `theme.css`, with transitions for state that
  can change back and keyframes only for content that appears once. What is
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
     (an alias) gives Terminal.
   - **Order:** a row that verifiably is an app shown is dropped, and the app
     takes its place. The rows keep the service's order; an app comes before
     a row with the same score. The list is cut to `limit`.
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
   clears the selection and a deferred Enter. A fatal failure (by severity,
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

The window does not report that the index is incomplete or still being built:
the footer no longer shows the reply's warnings (an incomplete reply can also
mean a lasting access, watcher or persistence problem, not only a scan under
way), and the conditions the reply carries ([§5.1](../ARCHITECTURE.md#51-conditions)) are not shown until the
Details view (issue #70).

The Rust side is [compass-ui.md](compass-ui.md). Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
