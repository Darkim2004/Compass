# Compass launcher

`compass-ui` is a graphical launcher, built with Tauri. This guide describes it on
Windows; [on Linux](#on-linux), from version 1.4.0, it works the same way but for what
is said there. It is a
resident, hidden search bar that a global hotkey shows centred on the monitor
under the cursor, about a fifth down from the top. It searches through the
Compass service, so the service must be running (installed, or a foreground
host on the same pipe). The hotkey toggles the bar; Esc clears the text, then
hides it; it also hides when it loses focus. A tray icon (Show, Open settings
file, Clear history, Check for updates, Quit) is the way back in, and a second launch just shows the bar. The
bar has an Acrylic background on Windows 11.

Type to search. The search is ranked and covers files and folders, with the
best match first (exact names, then prefixes and word starts; applications
and their Start Menu shortcuts get a bonus). From 3 characters it also tolerates typos, so `notpead` finds
`notepad.exe`. Several words find the names containing every word, in any
order, each with its own typo tolerance: `report q3` finds `Q3 report.pdf`
and `code visual` finds Visual Studio Code (see the
[CLI reference](CLI.md#how-the-query-matches-a-name)). A query with `*`, `?`,
`[` or `{` is a wildcard pattern and is matched as typed. The window opens below the bar as soon as there is text and
shows up to 8 rows; the list scrolls up to `limit` results. Each row has the
file's icon, its name, its folder and its type (Application, PDF, Folder and
so on); applications and shortcuts are shown without `.exe`, `.lnk`, `.url` or
`.appref-ms`, as in the Start menu. Hidden and system files are dimmed.

An app is also found by its initials: `vsc` finds Visual Studio Code and `gc`
finds Google Chrome. The letters start words of the app's name, in order, and
words may be skipped. A letter may also continue a word, as long as two words
or more are used: `vscode`, `gchr`. Initials alone rank after names equal to
the text and apps starting with it: files named `gc` come before Chrome until
you have opened Chrome once after typing `gc`. Text that continues a word
ranks above files named exactly like it, so `vscode` shows Visual Studio Code
before the many `vscode` files. Only apps are found this way, not files, and
not with `:exact`, a wildcard or several words; with `:case` the capitals must
match (`VSC`).

## Filters in the bar

The CLI's filters can be typed in the bar as flags, `:name` or `--name`:
`report :type pdf :in ~\Work`. A value with spaces goes in quotes
(`:in "C:\My Files"`). Values mean what they mean in the CLI: kinds and
categories, relative dates and `~` are read the same way.

| Flag | Aliases | Takes |
| --- | --- | --- |
| `:type` | `:ext`, `--type`, `--ext` | extensions, `pdf,docx` |
| `:kind` | `--kind` | `file`, `folder` (or `dir`), `any`, or a category: `app`, `image`, `video`, `audio`, `document`, `archive`, `code` |
| `:in` | `:under`, `--in`, `--under` | a full folder path; `~` is your home folder |
| `:path` | `--path` | a wildcard pattern or text the path must contain |
| `:exact` | `--exact` | nothing; whole names only, without typos |
| `:case` | `:case-sensitive`, `--case`, `--case-sensitive` | nothing |
| `:fuzzy`, `:no-fuzzy` | `--fuzzy`, `--no-fuzzy` | nothing; turn typo tolerance on or off for this search |
| `:multi-word`, `:no-multi-word` | `--multi-word`, `--no-multi-word` | nothing; match several words each on its own, in any order, or the text as one piece, for this search (the CLI has only `--no-multi-word`, since word by word is its default) |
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

## Windows settings

The pages of Windows Settings and the single settings on them are results
too: `bluetooth` finds "Bluetooth & devices", `night light` the setting of
that name. The names are Windows' own, in your display language, and so are
the symbols. A single setting also shows the page it is on. The Open key
opens the page in Windows Settings and, for a single setting, goes to it.
Open folder and Copy path do nothing here: a line says why.

The Control Panel's tools ("Device Manager", "Power Options") and the tasks
Windows lists under them ("Edit the system environment variables") are
results in the same way, with their own icons and the type "Control Panel"; a
task also shows its tool. The Open key opens them as the Control Panel does,
and Windows asks for permission when one needs it. Windows itself opens some
of them in Windows Settings.

- Among results that match equally well, apps come first, then pages, then
  the Control Panel's tools, then files, then single settings and tasks;
  hidden files and files in folders such as `node_modules` come after those.
  What you open often still rises.
- When you type exactly the name of a tool (`mouse`), the page of Windows
  Settings that has it in its name ("Mouse settings") comes before the tool.
- Pages, settings and tasks are also found by the search words Windows keeps
  for them and does not show (`wlan`), two steps lower than by their name.
  Words that many tasks share (`setup`) are left out.
- They are shown for plain text only: any filter other than `:kind any`,
  `:exact`, `:case` and the switches leaves them out, as does a wildcard or
  a name with an extension.
- They are read once, in the background, when the launcher starts: a search
  in the first seconds may lack them, and after a change of the display
  language or a Windows update they are the old ones until the launcher
  starts again.
- Windows lists every setting it knows, so some do not exist on your PC (a
  touchpad's on a desktop). Opening one of those shows Windows Settings
  without going anywhere.
- Tools that other programs add to the Control Panel (`.cpl` files) are not
  included. Windows still runs them for a moment when it lists the Control
  Panel, inside Compass: if one of them makes the launcher close at each
  start, set `"windows_settings": false` in the settings file.

**Windows settings** in Settings (the `windows_settings` setting) turns them
all off.

## Calculations and conversions

An arithmetic expression or a unit conversion gets an answer, shown faintly
after the text, the way a flag completion is: `2*21` shows ` = 42`, and
`10 km in mi` shows ` = 6.21371192237 mi`. The file search still runs as
typed and the Open key still opens the selected row. Tab replaces the text
with the answer (`42`, `6.21371192237 mi`), so a calculation can go on
(`42/2=`). The answer stays wherever the caret is, and Tab acts from
anywhere in the text, but not while new text is being parsed. An answer is
computed only for text with no flags, chips included.

Text ending in `=` that has an answer is a calculation alone: nothing is
searched, the window stays at the bar's height, and the answer is shown
without the `=` sign (`2*21=` shows ` 42`). The Open key copies the answer to
the clipboard and hides the bar; Open folder and Copy path do nothing. Without
an answer (`checksum=`, `1/0=`) the text is searched as typed. If the copy
fails, an error row says why.

- Arithmetic: `+ - * /`, `^` (power, right to left, above a sign: `-2^2` is
  `-4`, `2^3^2` is `512`), `×` and `÷` for `*` and `/`, parentheses and
  signs. An answer needs at least one operator between two values, so `42`,
  `-5`, `(5)`, `7-zip` and `*.psd` have none. `x` and `%` are not operators
  (`1920x1080` stays a file name); there are no functions and no `e`
  notation. At most 100 characters.
- Decimal separators: `.` and `,` both read as the decimal separator, at most
  one in a number; `1.000,5` has no answer, and thousands separators are not
  read. The answer uses the separator the numbers used when they used only one
  kind; with none, or both, it uses the decimal separator of the Windows
  region (`,` only if the region says so).
- Digits: 12 significant digits, no trailing zeros, no digit grouping; once
  an answer reaches 12 digits before the separator it is rounded to a whole
  number and shown in full (`123456789012345.625+0` is `123456789012346`).
  There is no answer for a division by
  zero, a result that is not a number, a result of 10^15 or more, or a
  nonzero result below 10^-12. A sum or difference that is only rounding
  error of its operands is 0: `0.1+0.2-0.3` is 0, while
  `10000000000000-9999999999999` is 1.
- Conversions: `<number> <unit> in <unit>` or `to`, the unit glued or spaced
  (`10km in mi`, `10 km to mi`), in any case, with an optional sign before the
  number; one number, not an expression. The answer ends with the target's
  symbol, as listed first below, and that whole text is what Tab and the copy
  use. Units of different kinds, an unknown unit or a result out of the bounds
  above (`1 PB to B`) have no answer.

| Kind | Units (symbol first, then other accepted names) |
| --- | --- |
| Length | `mm`, `cm`, `m`, `km`, `in` (`inch`, `inches`), `ft` (`foot`, `feet`), `yd`, `mi` (`mile`, `miles`), `nmi` |
| Mass | `mg`, `g`, `kg`, `t`, `oz`, `lb` (`lbs`), `st` |
| Temperature | `°C` (`c`, `celsius`), `°F` (`f`, `fahrenheit`), `K` (`kelvin`) |
| Volume | `ml`, `cl`, `dl`, `L` (`l`, `litre`, `liter`), `m3` (`m³`), `floz`, `pt`, `qt`, `gal` (US fluid ounce, pint, quart and gallon) |
| Area | `mm2`, `cm2`, `m2`, `km2` (each also with `²`), `ha`, `ac` (`acre`, `acres`), `ft2`, `in2`, `mi2` (also with `²`) |
| Speed | `m/s`, `km/h` (`kmh`, `kph`), `mph`, `kn` (`knot`, `knots`), `ft/s` |
| Time | `ms`, `s`, `min`, `h`, `d`, `wk` |
| Data | `B` (`byte`, `bytes`), `KB`, `MB`, `GB`, `TB`, `PB` (powers of 1000), `KiB`, `MiB`, `GiB`, `TiB`, `PiB` (powers of 1024), as the CLI's `--size`; no single-letter `K`, `M`, `G` or `T`, which would clash with `m` and `t` |

### Currencies

`100 usd in eur` shows ` = 93.42 EUR`, with the European Central Bank's
daily reference rates: the euro and the 29 currencies the ECB publishes
([its list](https://www.ecb.europa.eu/stats/policy_and_exchange_rates/euro_reference_exchange_rates/html/index.en.html)).
A conversion between two other currencies goes through the euro.

- Form: `<amount> <currency> in <currency>` or `to`, the currency glued or
  spaced, with an optional sign; one amount, not an expression
  (`(10+5) usd in eur` has no answer). Currencies are their ISO codes in any
  case (`usd`, `Chf`), and `€`, `$`, `£` and `¥` stand for EUR, USD, GBP and
  JPY, before or after the amount (`$10 in eur`, `10€ to gbp`,
  `5 chf in $`). The answer ends with the target's ISO code.
- Rounding: the currency's minor units, 2 decimals (0 for JPY, KRW and ISK),
  and at least three significant digits below 1: `9.34 EUR`, `17287 JPY`,
  `0.0000934 EUR`. The decimal separator and the bounds are the calculator's
  above; there is no digit grouping.
- Rates: downloaded over HTTPS from the ECB when the launcher starts and the
  rates it holds are 12 hours old or more, then every 12 hours while it runs;
  a failed download is tried again after 15 minutes. The ECB publishes them
  on its working days, around 16:00 CET. They are kept in
  `%LOCALAPPDATA%\Compass\rates.json` and used offline; when they date from
  more than 7 days ago, the answer says so after the amount (` = 93.42 EUR
  (rates of 18 Dec)`), while Tab and the copy take only `93.42 EUR`. With no
  rates yet (the first start offline), currency text has no answer and is
  searched.
- New rates and the date note reach an answer already on screen at the next
  edit of the text; switching the `currency` setting off or on changes it at
  once.
- **Currency conversion** in Settings (the `currency` setting) turns it off:
  nothing is downloaded and currency text gets no answer; `rates.json` is
  kept, and a download already under way finishes but is not used.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| Tab | accept the suggestion, or put the [answer](#calculations-and-conversions) in the box, or make the flag being typed a chip |
| Up / Down, PgUp / PgDn | move the selection (the mouse also selects a row when it moves over it) |
| Enter by default, or a click | open the selected item, as a double click in Explorer would; on a [calculation](#calculations-and-conversions) (text ending in `=` with an answer) the key copies the answer instead |
| Ctrl+Enter by default | open its folder in Explorer with the item selected |
| Ctrl+Shift+C by default | copy its path (Ctrl+C stays a text copy in the box) |
| Ctrl+, | open [Settings](#settings) |
| Esc | clear the text and the chips; on an empty box, hide the bar |

The keys of the three actions can be changed in [Settings](#settings); the
rest of this page names them by their defaults, and the footer shows the keys
in effect. A key that Compass's own hotkey or another program holds is shown
in red in the footer, with the reason on its Settings row.

An action that works hides the bar, a copied answer included. One that fails (the file has just been
deleted, say) leaves it open with the reason in an error row, which goes away with
the next query. Enter pressed before the results arrive opens the first one
when they do, unless you move the selection or change the text first.

Windows drops a dot or a space at the end of a name, so for `report.txt.` it
would open `report.txt`. An item whose path Windows may take for another in this
way, or because of a reserved name such as `nul`, cannot be opened, shown in its
folder or dragged; the error row says so, and Copy path still gives its exact path.

A name with a character that is not valid Unicode shows `�` in its place. The actions use
the exact name, but the app that opens the file may not take it.

## Dragging a result

A file or folder row can be dragged out of the bar and dropped on another app
or folder, as from Explorer: to attach it to a mail, open it in an editor or
put it somewhere else. The drag starts once the pointer has moved more than 8 pixels
with the button held, so a click still opens. Rows from the list of
applications and Windows settings cannot be dragged; a program found as a
file can.

Copy, move and link are offered and the target chooses, as when the drag
starts in Explorer: onto a folder of the same drive it moves, onto another
drive it copies, Ctrl copies, Shift moves and Alt makes a shortcut. Compass
never deletes the original itself. Explorer and the desktop move the file on
their own; an app that expects the program the drag came from to delete it
ends up with a copy, and the original stays.

The bar closes when the drop completes or the target takes the keyboard, and
stays when the drag is cancelled, with Esc (which leaves what you typed) or by
releasing where nothing takes the file. While you drag, the bar stays on top, so a window behind it has to
be reached outside it. A completed drop counts in the
[history](#the-launchers-files) as opening the item does.

While Explorer is still copying what you dropped, another drag is refused and
the bar says so: try it again once the copy is done. You can go on searching
and opening meanwhile.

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
row as usual, and then Enter, Ctrl+Enter and Ctrl+Shift+C (or the keys you
set) act on it. A click opens the row clicked.

The footer has a gear that opens [Settings](#settings), and the three actions
above with their keys in effect: Open, Open folder and Copy path can also be clicked,
and act on the selected row as their keys do. They are dimmed when there is
nothing to act on (no row selected, or rows that do not match the text yet).
While an update is ready to install or available, a grey update button
appears beside the gear and opens Settings on its Updates page
([Updates](#updates)). The footer does not report the state of the index:
[Index status](#index-status) in Settings does. While
results are incomplete, the search is repeated while the bar is visible
(every second at first, then less often if the answer does not change), so
the rows complete without retyping. Opening the bar again with the old text
searches it again.

If the service cannot be reached (not running, not answering within 2 seconds,
or a pipe the launcher does not trust), the window shows a message below the
bar instead of the results and the footer, whatever is typed, and even when
applications would match: "Search unavailable", with a sentence saying what
is wrong and what to do (for a service that is not running, to start it with
`compass service start` as administrator), and a Retry button. A calculation
does not bypass it. The Open key
(Enter by default) retries at once and the button shows it; the
arrows and the mouse do nothing there. The window shows the bar first and
the message after 200 ms, so a service that answers at once never flashes
it. While the bar is visible the service is tried again every second, the
needle of the compass mark turning meanwhile (not with reduced motion), and
the results return without retyping once it answers. The gear at the bottom
left of the message opens Settings, which work without the service; the
update button sits beside it while an update is ready or available.

## Christmas look

From 22 to 28 December, by your computer's date, the window wears a
Christmas look: a string of lights at the top right corner, a Santa hat on the
compass mark, and snow falling over the search bar while it is empty. With
results shown, a small snowman stands near the gear (it is left out when the
buttons and keys leave it no room). Settings and the "Search unavailable"
message keep the lights and the hat.

The lights come on bulb after bulb each time the window is shown, then run
through slow patterns. Move the pointer across them and the bulbs flare and
swing. The snow stops as soon as you type and comes back when the box is empty
again. With reduced motion the lights are simply lit and no snow falls, and in
high contrast mode nothing is drawn. The look follows the date when the window
is shown, not while it stays open. The **Seasonal decorations** switch under
General turns it off (see [Settings](#settings)).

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
Its first page lists four categories; Up / Down and Enter, or a click, open
one:

- **General**: the hotkey, the keys of Open, Open folder and Copy path, the
  theme, Seasonal decorations, and Start at login (an installed copy only).
- **Search & history**: results per search, typo tolerance, words in any
  order, currency conversion, Windows settings, whether to remember what you
  open, and Clear history.
- **Index status**: what is indexed and what cannot be read, drive by drive
  ([below](#index-status)).
- **Updates & about**: automatic update checks, the Updates button (Check
  now, then Install and restart), the version, and a link that opens the
  settings file.

Esc or the back arrow goes up one level, and from the first page back to the
search, with its text and results as they were. A page's changes are saved
and applied when you leave it (Esc, the back arrow, or the window hiding), all
at once: the theme shows as soon as you choose it (the decorations, like the
other switches, apply when the page is left), a new result limit,
typo tolerance, words in any order or Windows settings searches the current
text again, and
currency conversion reads it again: an unchanged search keeps its results,
while a conversion ending in `=` is searched once its answer goes and stops
being searched when it comes back. A
change that cannot be saved stays on the page, marked "Not saved yet", and is
tried again at the next save. To change the hotkey, click its field and press
the new shortcut (a key with at least one of Ctrl, Alt, Shift and Win, Alt+Space and its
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

Under Hotkey, three rows set the keys of Open, Open folder and Copy path
(Enter, Ctrl+Enter and Ctrl+Shift+C by default). They are recorded like the
hotkey: click the row (or press Enter or Space on it) and press the
combination; Backspace or Delete restores that row's default, and Esc or
leaving the field stops recording. Unlike the hotkey, a key may be pressed
alone (Enter, F5). A combination is written as modifiers then one key
(`Ctrl+Alt+Shift+Key`), and the keys are told apart by Windows' virtual key
and the modifiers: the keypad's Enter is Enter, and with NumLock off the
keypad's 1 is End. The three keys must differ. A refused combination is said
on its row as an error line and nothing changes; an accepted one waits like
the other edits and is saved when you leave the page or the window hides. These
are refused:

- the Win key (Windows keeps it) and Esc;
- a key that types (letters, digits, Space, punctuation and the keypad's
  operators) without Ctrl or Alt;
- a key that moves or edits in the box (Backspace, Delete, Home, End,
  PgUp, PgDn, the arrows) without Alt, and Tab without Ctrl or with Alt;
- the box's editing combinations (Ctrl+A, C, V, X, Y, Z, Ctrl+Shift+Z,
  Ctrl+Shift+V, Ctrl+Insert, Shift+Insert) and Ctrl plus the comma key, which
  opens Settings;
- what Windows handles before the window (Alt+Space, Alt+Shift+Space, Alt+F4,
  Ctrl+Alt+Delete, Print Screen with any modifiers, Alt+Tab), and Pause with
  Ctrl, which Windows turns into Break;
- F12 with any modifiers (kept for debuggers), and Alt+keypad digits without
  Ctrl (they type a character by its code).

On a keyboard layout with AltGr (Italian, German and many others), Windows
reads Ctrl+Alt as AltGr, so Ctrl+Alt plus a key that AltGr turns into a
character types that character instead (Ctrl+Alt+E is € on both, and
Ctrl+Alt+Q is @ on German); recording such a key does nothing. Ctrl+Alt
with any other key works.

If a combination you press is held by another program, the row says so as the
hotkey row does. If the settings file was edited by hand while Settings was
open and would make two keys equal when you save, the shortcut changes of
that save are all dropped together (the other settings are still saved) and
the row of the key you changed says so; with Settings already closed, a
notification does ("Your shortcut changes were not saved: with the keys in
the settings file, Open and Open folder would both be Ctrl+P.").

Each time the window shows, and whenever the keys change, Compass checks
that each key is free. A key that is Compass's own hotkey is reported as
"Alt+Space is the hotkey that shows Compass."; one that another program has
registered (AMD Software: Adrenalin Edition, for instance, holds Ctrl+Shift+C)
as "Ctrl+Shift+C is already used by another program or by Windows." The key's
keycaps in the footer then turn red and its Settings row shows the message as
an error line while the row shows that key, and General is marked on the
first page. There is no notification. Only programs that register their key
with Windows are found: one that reads the keyboard with a hook, or
otherwise swallows the key, is not reported; the check is a sample taken
when the window shows, so a program that takes the key later is seen at the
next show; and the check registers the combination for an instant, so a
press of it at that very moment can be lost. While a key row records,
Compass's own hotkey still shows and hides the window, so it cannot be
recorded there, and the release of a key Compass's hotkey uses is not
reported as taken, whatever its modifiers.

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
error in it: a change that failed or is not saved yet, a configured
hotkey that could not be registered, or a window key that is taken. A refused shortcut you tried while
recording and a warning do not mark it, and neither does an update, which
the update button beside the gear shows.

Clear history is a red button that asks twice: the first click changes its
label to "Click again to clear", and a second click within 3 seconds deletes
the history; otherwise the label goes back. The row then says "History
cleared." or why a file could not be deleted, until you leave the page. It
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
notification, or at the top of the page when Settings is open. This holds for
the three keys too: an invalid one keeps the key in effect, and when two of
them are equal (`open_key and open_folder_key are both Ctrl+Enter`) all three
keep the keys in effect. A deleted file is written again, with the
settings in effect, when Settings next opens or saves or when you choose
"Open settings file".

### Index status

The page opens with a sentence on the whole index and the number of files
and folders in it:

- **Everything is indexed**;
- **Indexing** and the drive (or how many): files that are not indexed yet are
  missing from the results. On an NTFS drive the names can be searched first,
  while sizes and dates are still being read;
- **Some files may be missing**, and which drives to look at;
- **Search unavailable**, when the service cannot be reached.

The bar shows how the files and folders are spread over the drives. Yellow is
what cannot be read: a thin slice at the end of a drive when some of it is
missing, the whole part when the drive cannot be read or is not connected. A
drive being indexed has a light moving over it, and an empty outline is a
drive Compass does not index, such as the one Google Drive creates (only your
own account can open it). Drives with few files are drawn wide enough to be
clicked, so their width is not to scale.

Choose a drive in the bar or under it (the arrow keys move along the names)
to see its details: the file system, whether all names, and all sizes and
dates, are in the index, how its changes are followed, when something on it
last changed in the index, and when it was last scanned in full. Below are
its problems, if any; one that has an arrow opens to list the paths. Problems
that belong to no drive, such as an index that cannot be saved, are in a box
of their own.

While a drive is being indexed, or the service cannot be reached, the page
asks the service again every 2 seconds; **Pause refresh** stops that until you
resume it or leave the page. Otherwise it shows the state at the moment you
opened it. **Copy details** copies everything on the page as text, paths
included, to paste into an issue (read it first: folder names can be
private), and **Open log folder** opens the launcher's log.

The page needs a service of the same version to show the drives: an older one
gives only the total. `compass status` prints the same information
([CLI reference](CLI.md#checking-index-status)).

### The launcher's files

The launcher keeps a log in `%LOCALAPPDATA%\Compass\logs\compass-ui.log`
(about 1 MiB, with one older copy as `compass-ui.log.1`): its start, the
notifications it showed, when the service stopped or started answering,
actions that failed, with their paths, and start problems with no place in
the window (the window's edges not locked, an invalid DevTools port). It
never records what you type. If "Open log folder" (on Index status) cannot
open it, the page says why under the links, until you leave it.

The launcher's history is two separate files in `%LOCALAPPDATA%\Compass`.
`ui-history.json` keeps the values you used with `:type`, `:kind` and `:in`,
each with how often and when it was last used, so that completion offers them
first; at most 200 values per flag, the least used dropped first.
`ui-opened.json` keeps the files, folders and apps you opened, showed,
copied or dragged from the results, each with how often and when, and the letters you
had typed when you chose it; at most 500 items, the least used dropped first.
Both are recorded when you open, show, copy or drop a result, not as you type, and
both fade: a use counts half as much after 30 days without another. A
chooser ("Open with") or a permission prompt that you cancel still counts.

What you chose comes higher the next time you type the same letters, or
letters that begin or extend them, even above a closer match: once you open
Adobe Photoshop after typing `ph`, it comes before Phone Link, whose name
starts with those letters. Choosing it again lifts it further, within a
limit. How often you use an item counts too, but only among matches about as
close: frequent use alone never puts an item above a closer match. An item
remembered this way is found even when it is not among the results asked of
the service (`limit`), provided the index still holds it and the search's
filters admit it. An empty search box shows nothing, not recent items.

The tray's "Clear history" deletes both files without asking (if it cannot,
only the log says so), and the `history` setting turns both off. Deleting
the files by hand works only with the launcher stopped: a running launcher
keeps both in memory and writes them back at the next action.

| Field | Default | Meaning |
| --- | --- | --- |
| `hotkey` | `"Alt+Space"` | Shortcut that shows the bar, such as `Ctrl+Shift+K`; `Win` is accepted for the Windows key. If it cannot be registered, `Win+Alt+Space` and then `Ctrl+Alt+Space` are tried, and a notification says why and which is active, such as "Ctrl+Alt+F9 is used by another program; Ctrl+Alt+Space is active." |
| `open_key` | `"Enter"` | Key that opens the selected item, written as modifiers then one key joined by `+`, such as `Ctrl+Alt+K` (modifiers Ctrl, Alt, Shift, read in any case; `Control` is accepted for Ctrl; saved as `Ctrl+Alt+Shift+Key`). Key names: A to Z, 0 to 9, F1 to F24, Numpad0 to Numpad9, NumpadAdd, NumpadSubtract, NumpadMultiply, NumpadDivide, NumpadDecimal, Enter (NumpadEnter is accepted and saved as Enter), Space, Tab, Backspace, Delete, Insert, Home, End, PageUp, PageDown, Left, Up, Right, Down, Pause, PrintScreen, Semicolon, Equal, Comma, Minus, Period, Slash, Backquote, BracketLeft, Backslash, BracketRight, Quote. Combinations that [Settings refuses](#settings) are refused here; the three keys must differ. |
| `open_folder_key` | `"Ctrl+Enter"` | Key that opens the selected item's folder with the item selected; same form as `open_key`. |
| `copy_path_key` | `"Ctrl+Shift+C"` | Key that copies the selected item's path; same form as `open_key`. |
| `theme` | `"system"` | `"system"` follows Windows; `"light"` or `"dark"` forces one. |
| `seasonal` | `true` | Show the [Christmas look](#christmas-look) from 22 to 28 December. `false` never shows it. |
| `limit` | `50` | Results asked of the service per search, 1 to 200 (a larger value becomes 200 and is reported). |
| `autostart` | `true` | Start at your login, hidden in the tray. It applies to your account only, and only to an installed copy (under `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). If you switch Compass off in Task Manager's or Settings' startup apps, it stays off; `false` removes the entry. |
| `fuzzy` | `true` | Tolerate typos in plain query text of 3 characters or more. `false` matches only the typed text. `:fuzzy` and `:no-fuzzy` override it for one search. |
| `multi_word` | `true` | Match plain query text of two or more words word by word: names containing every word, in any order. `false` matches the text as one piece, spaces included. `:multi-word` and `:no-multi-word` override it for one search. |
| `currency` | `true` | Answer currency conversions such as `10 usd in eur`, with the European Central Bank's daily rates, downloaded every 12 hours (see [Currencies](#currencies)). `false` downloads nothing and gives currency text no answer; the saved rates are kept. |
| `windows_settings` | `true` | Show the pages of Windows Settings, the settings on them and the Control Panel's tools and tasks among the results (see [Windows settings](#windows-settings)). `false` leaves them out. |
| `history` | `true` | Remember the items you open from the results, to rank them higher, and the values used with `:type`, `:kind` and `:in`, to suggest them first. `false` neither records nor reads either history, and leaves their files alone. |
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

## On Linux

The launcher is in [the package](INSTALLATION.md#linux-packages), and is written for GNOME
on Wayland and tested there and on KDE Plasma. Start it once from the applications menu,
**Compass**; from then on it starts when you sign in. The search, the filters, the answers
and the settings are those of this guide. These are the differences.

**The hotkey** is **Super+Alt+Space** (Super is the Windows key), and who keeps it depends
on the desktop:

- **GNOME:** Compass adds it to GNOME's own keyboard shortcuts at its first start and says
  so. Change it in Compass's Settings, where Delete removes it, or in GNOME's.
- **KDE Plasma 6** asks you at the first start whether Compass may have it. Change it, or
  give Compass one after refusing, in System Settings, on the page Shortcuts.
- **Other Wayland desktops, and Plasma 5 on Wayland:** where the desktop gives Compass none, Settings
  say so. Add a shortcut of your own, in the desktop's settings, that runs
  `compass-ui --toggle`.
- **Other desktops on X11:** as on Windows, Compass takes it itself and you change it in
  Settings.

**The tray icon** is there where the desktop has a tray, as KDE Plasma does. A click shows the bar, and the
menu is the one on Windows. It also appears when the tray starts later, and comes back when the panel
restarts. GNOME has a tray only with an extension, which Ubuntu brings: there one click opens the
menu and a double click shows the bar. When Clear history cannot delete a file, a notification
says so. Without a tray nothing is missing: what the menu has is in Settings,
and Quit is in the applications menu.

**To quit**, choose Quit in the tray, or right-click Compass in the applications menu and choose
**Quit Compass**, or run `compass-ui --quit`. GNOME's shortcut, or one of yours that runs
`compass-ui --toggle`, starts it again. A hotkey that KDE keeps for Compass, or that Compass
takes itself on X11, does not: start it from the applications menu.

**The background.** On KDE Plasma, while the desktop effect **Blur** (or Better Blur DX) is on, the
bar is translucent and what is behind it is blurred. Everywhere else the bar is opaque. The bar
has a shadow where the desktop composites its windows, as GNOME and KDE Plasma do, and has X11 or
XWayland.

**Opening.** Enter opens a file with the application your desktop has for its type. Compass
never runs a program found as a file, only the applications in your menu. Ctrl+Enter shows
the item in the file manager. In place of Windows settings, the results have the pages of
GNOME's or KDE's settings. A page is found by its name and by the search words that the desktop
gives it: on KDE Plasma, `tap to click` finds the Touchpad page.

**Updates.** In a copy installed from a package, a new version is downloaded in the background
and its signature is checked. Choose **Install and restart** on the Updates page: the bar closes,
your system asks for the password, its package manager installs the package, and the bar of the
new version opens. Your settings stay and the service is updated too. If you cancel the question,
nothing changes and the button stays. If the installation fails, the page says why; all that the
package manager said is in `~/.local/share/compass/logs/update.log`. In any other copy, or where
`pkexec` is missing, the button opens the page of the new version:
[install the package](INSTALLATION.md#linux-packages) from there.

**Index status** names a disk by its label and the folder it is mounted on, such as "fedora (/home)",
or by the folder alone when it has no label. A listed folder that is not a disk of its own is named by its
path, and its details have the file system of the disk it is on. They say "Unknown" when the folder
is reached through a link, or is on a network disk or a ZFS pool.

**Files.** The settings are in `~/.config/compass/ui-settings.json`, the log and the history
in `~/.local/share/compass`.

**Known limits:**

- An update restarts your own launcher only: other accounts that are signed in keep the old one
  until they quit it or sign in again. So do you after installing a package by hand.
- On Wayland with several monitors the bar opens on the one in use only on KDE Plasma. On other
  desktops it opens on the primary one.
- On GNOME with Wayland, Escape does not cancel a drag: let go over the bar or the top
  panel instead. A drag there always copies, also with Shift.
- Quit Compass before you remove the package, or it stays until you sign out. On GNOME its
  shortcut stays in the settings and then does nothing: delete it in Settings > Keyboard >
  View and Customize Shortcuts > Custom Shortcuts.
