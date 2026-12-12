# Compass launcher

`compass-ui` is a graphical launcher (Windows only, built with Tauri). It is a
resident, hidden search bar that a global hotkey shows centred on the monitor
under the cursor, about a fifth down from the top. It searches through the
Compass service, so the service must be running (installed, or a foreground
host on the same pipe). The hotkey toggles the bar; Esc clears the text, then
hides it; it also hides when it loses focus. A tray icon (Show, Open settings
file, Clear history, Check for updates, Quit) is the way back in, and a second launch just shows the bar. The
bar has an Acrylic background.

Type to search. The search is ranked and covers files and folders, with the
best match first (exact names, then prefixes and word starts; applications
and their Start Menu shortcuts get a bonus). From 3 characters it also tolerates typos, so `notpead` finds
`notepad.exe`; a query with `*`, `?`, `[` or `{` is a wildcard pattern and is
matched as typed. The window opens below the bar as soon as there is text and
shows up to 8 rows; the list scrolls up to `limit` results. Each row has the
file's icon, its name, its folder and its type (Application, PDF, Folder and
so on); applications and shortcuts are shown without `.exe`, `.lnk`, `.url` or
`.appref-ms`, as in the Start menu. Hidden and system files are dimmed.

## Filters in the bar

The CLI's filters can be typed in the bar as flags, `:name` or `--name`:
`report :type pdf :in ~\Work`. A value with spaces goes in quotes
(`:in "C:\My Files"`). Values mean what they mean in the CLI: kinds and
categories, relative dates and `~` are read the same way.

| Flag | Aliases | Takes |
| --- | --- | --- |
| `:type` | `:ext`, `--type`, `--ext` | extensions, `pdf,docx` |
| `:kind` | `--kind` | `file`, `folder` (or `dir`), `any`, or a category: `app`, `image`, `video`, `audio`, `document`, `archive`, `code` |
| `:in` | `:under`, `--in`, `--under` | a full folder path; `~` is your profile folder |
| `:path` | `--path` | a wildcard pattern or text the path must contain |
| `:exact` | `--exact` | nothing; whole names only, without typos |
| `:case` | `:case-sensitive`, `--case`, `--case-sensitive` | nothing |
| `:fuzzy`, `:no-fuzzy` | `--fuzzy`, `--no-fuzzy` | nothing; turn typo tolerance on or off for this search |
| `:size` | `--size` | `>10MB`, as `--size` |
| `:created`, `:modified` | `--created`, `--modified` | `today`, `yesterday`, `7d`, `2w`, `3m`, or a comparison such as `>=2026-01-15` |
| `:attributes` | `:attr`, `--attributes`, `--attr` | `hidden,!system`, as `--attr` |

- A word is a flag only if its name is known: `C:\x` and `:)` are searched as
  typed. A word in quotes is always searched as typed, so `":type"` finds a
  file named `:type`.
- `:type` and `:attributes` given twice add up; for any other flag the last
  one counts, and a note above the results says so.
- `:kind` and `:type` together ask for what both allow: `:kind image :type png,pdf`
  searches for `png` and a note says `pdf` was left out. When they have nothing in
  common, a note says so, the list reads "No matches" and nothing is searched.
- A flag still being typed (`:typ`, `:modified >=2026-`) is left out until it
  is complete, so the results stay as they were. If it is still not valid
  once you type a space after it, or after a short pause, an error row above
  the results says what is wrong, and the rows of the last valid search stay
  below it, dimmed.
- A finished flag becomes a chip in front of the text. Backspace at the start
  of the text turns the last chip back into text; a chip's × removes it.
  When the chips would take more than about 40 % of the bar, the older ones
  collapse into a `+N` chip, so the newest chip and the text keep their room.
  Click `+N` for a small list of the hidden flags, each with its ×.
- From the keyboard, ← at the start of the text moves onto the chips, the
  newest first: ← and → move between them (→ past the last returns to the
  text), Delete or Backspace removes the chip, and Enter or ↓ on `+N` opens
  its list, where ↑ / ↓ move, Delete removes a flag and Esc returns to `+N`.
  Esc, Tab or typing goes back to the text.
- Flag names and values are completed as you type, shown faintly after the
  text: Tab accepts the suggestion and makes the flag a chip. Extensions,
  kinds and the folders under the one typed after `:in` are suggested, the
  values you used before first.

Apps from the Start menu are shown along with files only when the filters
could match them: not with `:type`, `:in`, `:path`, `:size`, the dates or
`:attributes`, nor with `:kind dir` or a category other than `app`.
`:kind app` shows the apps and the files with an application's extension.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| Tab | accept the suggestion, or make the flag being typed a chip |
| Up / Down, PgUp / PgDn | move the selection (the mouse also selects a row when it moves over it) |
| Enter, or a click | open the selected item, as a double click in Explorer would |
| Ctrl+Enter | open its folder in Explorer with the item selected |
| Ctrl+Shift+C | copy its path (Ctrl+C stays a text copy in the box) |
| Ctrl+, | open [Settings](#settings) |
| Esc | clear the text and the chips; on an empty box, hide the bar |

An action that works hides the bar. One that fails (the file has just been
deleted, say) leaves it open with the reason in an error row, which goes away with
the next query. Enter pressed before the results arrive opens the first one
when they do, unless you move the selection or change the text first.

## Status and errors

Notes and errors are compact cards above the results, with the rows' margins
and corners and not selectable: an error card (soft red, a circled "!") for a
failed action, an invalid value or an error the service reports, then an info
card (light blue, a circled "i") for each note about the typed flags. A long
message wraps onto more lines, and its text can be selected to copy it.

Hidden and system files show their name in a dimmer colour and say so beside
their type, as in `Document · Hidden`.

While an error row shows, the rows of the last valid search stay below it,
dimmed, under a muted caption, `Results for “query”`. Nothing is selected, so Enter
opens nothing at first; the arrow keys, PgUp / PgDn and the mouse select a
row as usual, and then Enter, Ctrl+Enter and Ctrl+Shift+C act on it. A click
opens the row clicked.

The footer has a gear that opens [Settings](#settings), and the three actions
above with their keys: Open, Open folder and Copy path can also be clicked,
and act on the selected row as their keys do. They are dimmed when there is
nothing to act on (no row selected, or rows that do not match the text yet).
While an update is ready to install or available, a grey update button
appears beside the gear and opens Settings on its Updates page
([Updates](#updates)). The footer does not report the state of the index:
nothing in the window says that
results may be incomplete or that the service is still scanning. While
results are incomplete, the search is repeated while the bar is visible
(every second at first, then less often if the answer does not change), so
the rows complete without retyping. Opening the bar again with the old text
searches it again.

If the service cannot be reached (not running, not answering within 2 seconds,
or a pipe the launcher does not trust), the window shows a message below the
bar instead of the results and the footer, whatever is typed, and even when
applications would match: "Search unavailable", with a sentence saying what
is wrong and what to do (for a service that is not running, to start it with
`compass service start` as administrator), and a Retry button. Enter retries at once; the
arrows and the mouse do nothing there. The window shows the bar first and
the message after 200 ms, so a service that answers at once never flashes
it. While the bar is visible the service is tried again every second, and
the results return without retyping once it answers. The gear at the bottom
left of the message opens Settings, which work without the service; the
update button sits beside it while an update is ready or available.

## Building and starting the launcher

To build it you need Node.js 24 in addition to Rust. From the repository
root:

```powershell
cd ui; npm ci; cd ..
ui\node_modules\.bin\tauri build --no-bundle
```

This writes `target\release\compass-ui.exe`. [DEVELOPMENT.md](../DEVELOPMENT.md)
has the development run and the details. The [setup program](INSTALLATION.md#setup-program)
installs it. For a manual install, put it beside `compass.exe` and
`compass-service.exe` and run `compass service install`, which copies it to
`C:\Program Files\Compass` with them. Each user starts it once (from the
Start menu's Compass entry, which the setup adds, or
`C:\Program Files\Compass\compass-ui.exe`); from then on it starts at their
login, hidden in the tray, unless `autostart` is `false`.

## Settings

The gear in the footer (or on the "Search unavailable" message), or Ctrl+,
from the search, opens Settings in the window, at the size of the results.
Its first page lists three categories; Up / Down and Enter, or a click, open
one:

- **General**: the hotkey, the theme, and Start at login (an installed copy
  only).
- **Search & history**: results per search, typo tolerance, whether to
  remember filter values, and Clear history.
- **Updates & about**: automatic update checks, the Updates button (Check
  now, then Install and restart), the version, whether the search service
  answers, and links that open the settings file and the log folder.

Esc or the back arrow goes up one level, and from the first page back to the
search, with its text and results as they were. A page's changes are saved
and applied when you leave it (Esc, the back arrow, or the window hiding), all
at once: the theme shows as soon as you choose it, and a new result limit or
typo tolerance searches the current text again. A change that cannot be saved
stays on the page, marked "Not saved yet", and is tried again at the next
save. To change the hotkey, click its field and press the new shortcut (a
key with at least one of Ctrl, Alt, Shift and Win, Alt+Space and its
combinations such as Alt+Shift+Space included); it applies and is saved at
once. Esc cancels, and Backspace restores Alt+Space. If Windows refuses the
shortcut, the field says so ("Ctrl+K is used by another program." or "Ctrl+K
couldn't be registered.") and the old one stays. If another program has
registered the combination you press, Windows gives it that program's
press and Compass sees only the release; the field then says that the
combination "is already used by another program or by Windows" and keeps
listening for another. That works when you hold the modifiers, press the
key and let go of the key first. It does not tell when you release a modifier
before the key, for a combination Windows handles itself, such as Win+E, or
for a program that also swallows the release; the field then keeps waiting.

A setting says what is wrong with it, or what happened, on its own row, in
a line under its label with an icon: a red error (a change that could not
be applied or saved, "Not saved yet", a shortcut Windows refused), an amber
warning (the setting took effect with a problem, such as a history file that
could not be read, so the history starts empty), or a plain note (the update
state, "History cleared."). A warning stays until the setting is applied
again without it. Problems found at start show on their rows, not in
notifications: the history on Search & history, and the startup entry on
Start at login, which is tried again the next time Settings opens or saves.
On the first page a red circled "!" before a category's arrow marks an
error in it: a change that failed or is not saved yet, or a configured
hotkey that could not be registered. A refused shortcut you tried while
recording and a warning do not mark it, and neither does an update, which
the update button beside the gear shows.

Clear history is a red button that asks twice: the first click changes its
label to "Click again to clear", and a second click within 3 seconds deletes
the history; otherwise the label goes back. The row then says "History
cleared." or why the file could not be deleted, until you leave the page. It
is dimmed while the history is off.

Settings are stored in `%APPDATA%\Compass\ui-settings.json`, created with the
defaults on first start. The file can also be edited by hand. While Settings
is closed, a saved edit applies on its own within about a second (the
launcher watches the file's folder); while Settings is open it applies when
you leave the page or the window hides. A field left out of the file takes
its default. At start, an invalid field also takes its default, and a file
that cannot be read or is not valid JSON leaves all the defaults; either
problem is reported once, in a notification worded as Settings words it.
Later, an invalid field keeps the value in effect and is reported in a
notification, or at the top of the page when Settings is open. A deleted file is written again, with the
settings in effect, when Settings next opens or saves or when you choose
"Open settings file".

The launcher keeps a log in `%LOCALAPPDATA%\Compass\logs\compass-ui.log`
(about 1 MiB, with one older copy as `compass-ui.log.1`): its start, the
notifications it showed, when the service stopped or started answering,
actions that failed, with their paths, and start problems with no place in
the window (the window's edges not locked, an invalid DevTools port). It
never records what you type. If "Open log folder" cannot open it, the page
says why under the links, until you leave it.

The launcher's history, `%LOCALAPPDATA%\Compass\ui-history.json`, is a
separate file: it keeps the values you used with `:type`, `:kind` and `:in`,
each with how often and when it was last used, so that completion offers them
first. A value is recorded when you open, show or copy a result of a search
that used it, not as you type. It keeps at most 200 values per flag, dropping
the least used first. The tray's "Clear history" deletes it without asking
(so does deleting the file; if it cannot, only the log says so), and the
`history` setting turns it off.

| Field | Default | Meaning |
| --- | --- | --- |
| `hotkey` | `"Alt+Space"` | Shortcut that shows the bar, such as `Ctrl+Shift+K`; `Win` is accepted for the Windows key. If it cannot be registered, `Win+Alt+Space` and then `Ctrl+Alt+Space` are tried, and a notification says why and which is active, such as "Ctrl+Alt+F9 is used by another program; Ctrl+Alt+Space is active." |
| `theme` | `"system"` | `"system"` follows Windows; `"light"` or `"dark"` forces one. |
| `limit` | `50` | Results asked of the service per search, 1 to 200 (a larger value becomes 200 and is reported). |
| `autostart` | `true` | Start at your login, hidden in the tray. It applies to your account only, and only to an installed copy (under `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). If you switch Compass off in Task Manager's or Settings' startup apps, it stays off; `false` removes the entry. |
| `fuzzy` | `true` | Tolerate typos in plain query text of 3 characters or more. `false` matches only the typed text. `:fuzzy` and `:no-fuzzy` override it for one search. |
| `history` | `true` | Remember the values used with `:type`, `:kind` and `:in`, to suggest them first. `false` neither records nor reads the history, and leaves its file alone. |
| `updates` | `true` | Check for a new version a minute after the launcher starts and then daily, and download it in the background (an installed copy only). `false` checks only when you choose "Check for updates" in the tray or Check now in Settings. See [Updates](#updates). |

## Updates

The launcher looks for a new version in the latest GitHub Release: a
minute after it starts and about once a day while it runs (the `updates`
setting), and whenever you choose **Check for updates** in its tray menu or
**Check now** in Settings.
Nothing is installed without you choosing it.

- In a copy installed by the setup program, a new version is downloaded in
  the background, and its signature is checked against the key built into
  the launcher. There is no notification: the window shows a grey update
  button beside the gear (also on the "Search unavailable" message), which
  opens Settings on the Updates page, and the tray item becomes **Install
  Compass x.y.z and restart**. On the page, the Updates row has one button
  that follows the update: **Check now**, a spinner while it checks,
  "Downloading Compass x.y.z · 42%" with a progress bar while it downloads,
  then **Install and restart**, and "Installing Compass x.y.z…" once it has
  started. Choosing Install (or the tray item) first saves the settings
  (if they cannot be saved, nothing is installed and the page says why),
  hides the window and runs the new setup as an upgrade, which normally
  shows only its progress: Windows asks for administrator rights (a
  standard user is asked for an administrator's password), the launcher
  closes, and the setup keeps the service, the index, the configuration and
  every user's settings and startup entries, as a manual upgrade does, then
  starts the launcher again. If you decline the prompt, nothing changes and
  the button and the item stay. If another program holds one of Compass's
  files open (a terminal running `compass`), the setup asks to retry or
  cancel; after a cancel the service and the launcher start again and the
  update is offered again. A downloaded update waits in
  `%LOCALAPPDATA%\Compass\updates` until it is installed or superseded.
- A copy installed with `compass service install`, or one run from a build,
  is not updated in place: the update button shows when a new version
  exists, the Updates row says "Compass x.y.z is available." and its
  **Download update** opens the release page, as does the tray item
  **Download Compass x.y.z**.
- **Check now** shows what it found on the Updates page only (the latest
  version, a new version, or why it failed) and never notifies; the result
  stays until you leave the page. **Check for updates** in the tray notifies
  its outcome instead: the latest version, a new version, or why it failed. An
  automatic check that fails (no network, for example) is only logged and
  tried again the next day.
  A version older than the running one is never offered.
- An installation started from the page that cannot begin (the settings
  cannot be saved, or the downloaded setup no longer verifies and is
  dropped, so Check now is offered again) says why on the Updates row. One
  started from the tray, or one that fails after the window has hidden for
  the setup, says why in a notification.
- If an update fails while it installs (a file in use, for example), the
  setup starts the service and the launcher again, which then shows its
  search bar. Files it had already replaced stay replaced, so the launcher
  offers the same update again until it has been installed completely.

The launcher's log records each check and its result. For testing an upgrade
against a feed of test builds, `COMPASS_UPDATE_FEED` names another feed; the
update it offers must still be signed with the key built into the launcher.
