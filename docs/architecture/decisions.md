# Decisions of the user

What the user decided about Compass, in full, with the dates and the issues. [AGENTS.md](../../AGENTS.md)
sums up those that a change breaks most easily; a decision that it tells whole is not
repeated here. Do not reverse one without asking.

Where this document and another differ, this one is right about what was decided, and the
document of the subsystem about how the code does it. The difference is a defect: fix it. A
decision made or changed is written here, in its summary in AGENTS.md if it has one, and in
the document of the subsystem, in the same change.

## Search

### What a typed value means

What a typed value means (kind aliases and categories, relative dates,
`~`, when fuzzy applies by default) is decided once, in
`compass_core::input`, for the CLI and the launcher alike, never in one
client. User decisions: the CLI is ranked, fuzzy and multi-word by
default (`--no-rank`, `--no-fuzzy`, `--no-multi-word`), files only; a
category and explicit
extensions intersect, and an empty intersection sends no request (exit 1),
never `extensions: []`.

### Ranking

Ranking: all weights are constants at the top of `rank.rs`; the top `limit`
is exact; match class dominates. User decisions: exact name and exact stem
are one tier (plus an app stem ending with the query at a word start);
folders get no exact-name or recency bonus; ties go to shorter name, then
shallower path, then lower slot; a ranked query is fuzzy only from 3
characters. Keep the differential ranking test passing.

### Several words

Several words ([several words](compass-core.md#search)).
User decisions (2026-12-19, issue #27): each word matches on its own, in
any order, literally or within its own typo budget as a prefix at a word
start; the multi-word signals add up within a class; a file whose stem or
name is the phrase alone gets the exact-name bonus inside `Phrase`, never
a class of its own, and folders get none. Typo semantics are not narrowed
for speed and no word-start index is added: a typo in every word may walk
every name (a documented known limit).

### Helper threads

A long ranked walk is split over
helper threads (issue #186, user decisions 2026-12-23): threads that last one
walk, no resident pool, at most three shared by all searches; a search that
finds none free goes on alone and never waits, and the results stay exact.

## Volumes and drives

### Missing journals

Missing journals (issue #95, user decisions 2026-11-25, 2026-12-04): a
scan whose query fails with exactly `ERROR_JOURNAL_NOT_ACTIVE` creates the
journal (`journal_creation.rs`) unless `config.json` says
`create_journals: false`, asking 32 MiB / 8 MiB and reporting what NTFS
gives (`scan.journal_created`, info), also after a deletion while running.
Only on the volume the polls saw on the letter, opened by its GUID and
checked by serial on the same handle (fixed, NTFS, writable), never through
a letter; only when every root of the unit is that volume's own folder; an
active journal is never changed. A root that is a link is another unit and
does not stop its drive's journal (user decision 2026-12-21).

### Roots that are links

Roots that are links (issue #211, user decisions 2026-12-21): a listed root
that is a junction, a symbolic link or a mounted folder, or lies under one,
even on the same volume, is a unit of its own: walked without file IDs,
watched, scanned every 15 minutes and at each start, never resumed; its
drive keeps its journal and restarts. A file ID never enters the tree of
a volume it does not come from. A path belongs to the innermost unit
(`unit_of`), a unit is read only through its own scope (`UnitScope`), and
what changes at or above a nested root in the drive has that root scanned
again (`unsettled_by`).

### Watched roots

Watched roots (issue #99): what a watch reports of itself (lost changes,
or its end) goes to the root's record in `WatchSet`, which outlives the
watch; the root says so at once (`watch.events_lost`) and only a walk made
while one watch stayed whole and quiet, from before the walk until the
scan is published, settles it. A recovery walk that fails leaves the root
waiting `RECOVERY_RETRY`.

### What no watch reports

What no watch reports (issue #123): a forced dismount, and a watched folder
renamed or moved. A watch pins its root where it can (a handle and its final
path by volume GUID; a share has none; on Linux its device and inode, with
nothing held open), checked after each drive poll and as
a scan is published; a mismatch ends the watch and keeps the guard. The pin
is closed with the watch, before notify's `unwatch`, a guard's release
included.

### What a start publishes

A start publishes only what it resumes (user decision 2026-11-28, issue
#39): what the cache holds of any unit scanned instead (a watched one, a
changed scope, another volume, an identity that cannot be read) is not
read or served until its scan replaces it. Saved or parked entries that
are resumed, at start or while running, are staged: in the index but
hidden from search (`SearchIndex::hide`) until their own journal has
caught up and the letter is checked again to hold the same volume; otherwise
they are discarded unserved (user decision 2026-11-29). A saved unit not indexed now is
forgotten in the store, with no rebuild, unless it shares paths with a
unit indexed now (`leaves_whole`, issue #97).

### Volume identity

A volume is its fingerprint, its volume GUID plus its serial (issue #39,
user decision 2026-11-28), saved with its unit's note as verified (a
confirmed scan or a resume), never taken from whatever is on the letter
now. The journal ID is only the replay check. Only a positive mismatch
acts; an identity that cannot be read says nothing: nothing is forgotten
or moved on it, and a unit a start could resume is parked and waits for a
probe (`unverified`).

### Drives that come and go

Drives that come and go (issue #94, user decisions 2026-11-25): the
scanner polls the drive letters and tells volumes apart by identity, not
letter; a probe that fails says nothing, and a volume is gone only when
missing twice in a row. A drive found automatically that goes away leaves
silently, with no condition and no scan due; a listed root whose drive is
missing keeps `scan.drive_missing`, which asks for no scan. A drive that
arrives is scanned on its own. Watcher signals carry their watch's tag,
and a dropped watch's are ignored; they are read after the drive probe.
Anything read through a letter is committed or published only when the
letter positively holds the same volume (its own GUID, never one filled
in); a unit whose drive the last probe missed, or changed while it was
read, is scanned only once a probe positively finds its volume, and is
indexing meanwhile, unless the service cannot read the drive (issue #228):
a letter it could not open in two polls in a row is reported
(`scan.drive_unreadable`, a warning that asks for no scan) until a poll
confirms its volume or finds it gone, and nothing waiting on it counts as
indexing. A drive found automatically that is known to be outside what
Compass indexes is info (`scan.drive_unsupported`), without effect on
`complete` or an exit code (user decision 2026-12-22): only Google Drive's,
recognised by the client as its own account (`known_drives.rs`) from the
volume's drivers, never from a letter, a file system or a refused open,
and only if nothing of it was ever served; any doubt keeps the warning. One exception (user decision 2026-11-29): a unit
`unverified` at start is scanned after 60 s (`UNVERIFIED_PATIENCE`) even
if no probe read its GUID, and that scan is published. What the store
holds of a unit whose fate a probe has yet to tell (not parked at start,
changed while it was loaded or resumed, a batch not confirmed) is kept
(`Persistence::keep`): every save leaves it as stored, however long the
probes take, until it is parked, forgotten, or replaced by a confirmed
scan of it; no scan waits for it.

### Parked volumes

Parked volumes (user decisions 2026-11-26, 2026-11-28): a departed drive
that a start could resume is kept in a file of its own under `parked\`,
never in memory or in `index.db`, and resumed when it is back, on any
letter, found by its fingerprint, with its journal continuing and its
scope, moved to the new letter, the one configured there (configured
roots and exclusions never move). Every departure is taken in before any
arrival. Kept for less than 30 days and 500 MiB in all,
oldest departures evicted first; the expiry takes the time as an argument
(test the boundaries with it).

### Safe removal

Safe removal of a watched drive (issue #104, user decisions 2026-12-01):
each watched root on a volume of its own letter has a device notification
(`windows/removal.rs`) whose callback releases the root's watch and its own handle
before it returns, and never vetoes. Until a probe tells what became of
the drive, the root is not armed or `due`, and its unit is not read
(`WatchSet::leaving`, checked where a read is admitted). A root leading to
another volume (a junction, a mounted folder) or to none is watched
without one. A watch ends only through its root's cell (`retire`, on a
closer thread), and none is armed while one is closing. notify's
`unwatch` is trusted to close (its CancelIo-failure leak is a known
limit).

## Linux

### Whole disks on Linux

Whole disks on Linux ([fanotify](compass-service/fanotify.md),
issues #220 and #221): in the service, one mark follows an ext4, XFS or btrfs file system, no others,
since a file handle that another one calls stale would lose a change in silence.
Such a disk has no 15-minute walk and no daily one either (user decision
2026-12-25, issue #261), so what the mark misses stays missed: an
overflow has it walked, a mark that went with its disk ends the watch, and an
event that cannot be read is an error. On btrfs the mark is on the top of the volume,
opened by handle; the unit never gets a call that mounts, `open_tree` included.

### Encrypted folders on Linux

Encrypted folders on Linux ([encryption](compass-service/encryption.md), issue
#270): what is in a locked fscrypt folder is not indexed, since its names are encoded, the
folder itself is, and when it is locked again its files leave the index within seconds (user
decision 2026-12-25). No event tells of either: the 5 s round asks for the keys, and so does each
batch of changes once it was read, never before. "Partly removed" is locked, events below a
locked folder are dropped, and a locked folder gets no inotify watch, which would keep the
kernel from locking it.

### Watches on Linux elsewhere

Watches on Linux elsewhere ([inotify](compass-service/inotify.md), issue
#217): a path is sent only after every folder at or below it that the walk
would enter has its watch, added through the descriptor that then lists it,
never by path. Watches and walks leave out the same things: the exclusions and
whatever is mounted below a root, and a mount table that cannot be read is an
error. An overflow ends the watch. A folder that fails to be read, such as a damaged one, is
left out alone and tried again every 15 minutes (issue #330). User decisions 2026-12-24: a root with more
folders than 80% of `max_user_watches` is not watched in part but left to the
15-minute walk; folders that cannot be read keep `complete` false, and nothing
more is excluded by default than the caches and the trash of the home folder.

### A foreground host on Linux

On Linux a foreground host keeps `config.json` in `~/.config/compass` and the
index and the log in `~/.local/share/compass` (user decision 2026-12-24);
`COMPASS_DATA_DIR` puts them all in one folder.

### Hard links and renamed folders on Linux

User decision 2026-12-26 (issue #227): do the hard-link fix, and measure what it does to ordinary files to see whether it is worth it.
The names of a hard-linked file change together ([how](compass-core.md#the-other-names-of-a-file-on-linux)). Ordinary files
[gain nothing and pay nothing](../BENCHMARKS.md#hard-links-on-linux-2026-12-26).

Renamed folders are not followed by ID: they are walked again. One of 100,000 entries is found under its new path in less
than half a second, or in 0.6 to 1.6 s when nothing of it is in the disk's cache.

### Who sees what on Linux

User decisions 2026-12-26 (issue #226, [how it works](compass-core.md#what-an-account-may-see),
[who asks](compass-service/ipc.md#linux-the-unix-socket)), which replace "only root and the
members of `compass` may search" of 2026-12-24:

- root and the members of the group `compass` see every indexed name.
- Every other account can search too, and sees only the names in folders that it could open itself.
- What is in an open folder below one that can be passed but not listed (0711) is shown, although the
  path then tells the names of the folders above.
- The packages add nobody to the group.

Windows stays as it is: every local account sees every name.

### The Linux service

The Linux service ([host](compass-service/host.md#the-service-on-linux),
[disks and mounts](compass-service/mounts.md), issue #220):
without `roots`, one root per disk of the computer, chosen from the mount table;
a mount that is not on a block device is never touched for it. User decisions 2026-12-24: USB disks and sticks
and SD cards are not indexed unless listed; Linux 5.10 is the oldest kernel.
A folder mounted on itself is part of the disk around it, since systemd does that
to the service. The unit grants only what the code uses, and nothing that hides or
replaces a folder. What the unit cannot tell apart, the service refuses itself (issue #284).
The service runs as `_compass`, never as root (issue #269,
[what that closes](compass-service/host.md#the-service-on-linux)).

## Installation

User decisions (2026-11-22):
- Two routes, one owner each: the setup program (Tauri's NSIS bundle,
  `tauri.installer.conf.json`, `installer/hooks.nsh`) and
  `compass service install`. The installation logic stays in `install.rs`;
  the hooks only call `compass-service.exe`. A setup-owned installation
  refuses `compass service install`/`uninstall`. Keep `--stop` and the
  `--installer-*` flags working across versions.
- Per machine, always in `%ProgramFiles%\Compass`, all three programs, no
  component or folder page; an all-users Start menu shortcut with the
  AppUserModelID `dev.compass.launcher`; never a machine-wide autostart.
- The launcher's autostart is its own `HKCU` Run entry
  (`compass_service::startup`), never `HKLM`, and an entry switched off in
  Task Manager stays off. Removal touches only loaded user hives, and only
  entries starting the removed executable; offline profiles are never loaded.
- Uninstall keeps the data; purge also deletes `%ProgramData%\Compass` and
  the current account's launcher files, never other users'. Upgrades keep
  the service, data and startup entries.
- Unsigned for now; one workspace version; a `v<version>` tag publishes the
  setup (attestations once the repository is public). MSVC builds only.

### Linux packages

User decisions (2026-12-26, issue #224;
[how they work](compass-service/host.md#the-linux-packages)):
- A `.deb` and an `.rpm` first, for x86-64; Arch later.
- They are attached to each GitHub release, and a newer one is installed over the older, by hand
  or [by the launcher](#updates-on-linux). No repository of our own for now, so no signing key
  to keep.
- Nobody is added to the group `compass`: every account can search
  ([who sees what](#who-sees-what-on-linux)), and the installation says how to add one. At first
  the account behind `sudo` was added; that was never released.
- Removing keeps the index, the log and the configuration, and `apt purge` deletes them. An
  `.rpm` has no purge: the guide has the commands.

## Updates

User decisions (2026-11-24):
- The launcher updates itself through `tauri-plugin-updater`, from Rust
  only (the page keeps `core:default`). It checks a minute after start and
  daily (`updates` setting, default on) and from the tray; it downloads
  before announcing; it installs only when the user chooses it, by running
  the setup in passive mode (`/P /UPDATE /R`), never `quiet`. Only a copy the
  setup program owns is updated in place; others get a link to the release.
- Announcements (user decisions 2026-12-12, issue #156, replacing "a
  notification and the tray item, never in the window"): a version found
  is announced in the window only, by a grey update button beside the gear
  (the footer's and the fatal screen's) that opens Settings on Updates,
  and by the tray item; no notification. Check now's outcome, failures
  included, is shown on the Updates page only, until the page is left. A
  check started from the tray notifies its outcome, a version found
  included; an installation that fails after the window has hidden for the
  setup is a notification. The page's Install saves the settings first and
  seals them until that attempt ends.
- The feed is the latest GitHub Release's `latest.json`
  (`compass_service::release`), so the repository must be public.
  `compass status` only adds `update.available`; the CLI installs nothing, and
  asks nothing outside Windows until there are Linux releases.
  The service never touches the network.
- The updater public key in `tauri.conf.json` is permanent: never change
  it. The private key is the `Release` workflow's secret only; test builds
  use their own key (DEVELOPMENT.md §8). `requireSignedVersion` stays on and
  downgrades stay refused.
- Before replacing files the setup runs the installed copy's
  `compass-service --installer-prepare`, which ends the launchers of every
  session and stops the service; it exits 0, 2 when no service exists, and
  3 when it fails, which stops the setup before a file is replaced (1 is a
  copy too old to know the flag: the hook falls back to `--stop`). Keep the
  flag and these codes across versions.

### Updates on Linux

User decisions (2026-12-28, issue #310, replacing "the launcher never installs a new version"
of issue #225 and "a new package is only installed by hand" of issue #224;
[how it works](compass-ui-linux.md#updates)):
- In a copy that a `.deb` or an `.rpm` installed, Install on the Updates page installs the new
  package. As on Windows, it is downloaded and verified before it is announced, nothing is
  installed that the user did not choose, and never an older version.
- The system's own package manager does it, started with `pkexec`, so that the system asks for
  the password in its own words. The launcher never replaces a file, never sees the password, and
  no program of ours runs as root for it. A question that is cancelled changes nothing and is no
  error.
- Afterwards the new launcher starts by itself and its bar opens.
- A copy that no package owns, or a system without `pkexec`, keeps the link to the release's page.

## Launcher

### Initials

Initials (issue #191, user decisions 2026-12-23): a catalog app, never a
file, also matches a query that starts two or more words of one of its
names, in order (`vsc`, `gc`), words skipped or continued (`vscode`), unless
that name holds the query as typed. Initials alone rank below names equal to
the query and apps starting with it, above files starting with it; a
continued word ranks above files named exactly the query, below an app so
named, and so above apps that only start with it (for ordinary files and
catalog apps; an unlisted Start menu shortcut can fall on either side).
Weights are in `rank.rs`; the service, the index and the CLI do not know
initials.

### Flags typed in the bar

Flags typed in the bar are read only by `query_syntax.rs` (its `FLAGS`
table); the page never tokenizes, it chips what the parse returns and
searches when the parse's key changes. User decisions (2026-11-19): `:in`
takes a full path only; apps are kept for `:kind file`, `any` and `app` and
the switches, and dropped by every other filter (`shows_apps`); the history
of used values is `%LOCALAPPDATA%\Compass\ui-history.json`, on by default
(`history`), cleared from the tray, 200 values per flag, recorded only when
an action runs on a result.

### Opened items

Opened items (issue #65, user decisions 2026-12-15 and 2026-12-19):
`ui-opened.json` beside the flag history, under the same `history`
setting and Clear history, recorded on Open, Open folder and Copy path:
per item its uses and its picks (the plain query it was chosen for; the
same letters count 1, a longer query starting with them 0.6, a shorter one
they start with 0.4), both faded by `frecency::score`. Lifts live only in
the launcher's merge, never in the service's score, and are never
negative; picks may cross match classes (one fresh pick about one class,
capped at three), uses may not (`USE_MAX < MIN_CLASS_GAP`). Every lifted
item is a candidate: the remembered paths go in the Search request's
`also`, which the service checks against the request; the launcher reads
nothing from disk for them. An empty box shows only the bar.

### Windows settings

Windows settings (issues #28 and #232, user decisions 2026-12-23): the
pages of Windows Settings and the single settings on them, read from
Windows' own catalogue in the display language (no list of our own, no
fixed file name), each with its own symbol, and the Control Panel's tools
and tasks as the Shell lists them, with the Shell's icons, never another
program's `.cpl`; all under one switch, on by default (`windows_settings`,
on Search & history). At an equal match: apps, pages, tools, ordinary
files, single settings and tasks, then hidden and noisy files, by constants
in `search.rs` and best effort at the edges; a loose program counts as an
app; a hidden search word ranks two classes lower and is dropped only when
more than ten tasks share it. For a query that is exactly a tool's name,
the order is files named so, the page with it in its name, the tool. The
service, the index and the CLI do not know them, and an ID reaches Windows
only after a lookup in the list.

### Calculations and conversions

Calculations and conversions (issue #24, user decisions 2026-12-20): an
answer is shown as a ghost after the text wherever the caret is (a
completion still needs the caret at the end), the file search runs as
typed and the Open key opens the row; text ending in `=` with an answer is a
calculation alone (no search) whose Open key copies the answer, and Tab
replaces the text with it. A decimal separator is the one the numbers used,
else the Windows region's. The fatal screen still wins, a calculation
included. The answer comes from Rust with the parse (`answer.rs`); the page
never computes it.

### Currency conversion

Currency conversion (issue #206, user decisions 2026-12-20): the ECB's
daily reference rates only, downloaded by the launcher (never the
service) over HTTPS, on by default with the `currency` setting: at start
when the held rates are 12 hours old or more, then every 12 hours, a
failure retried after 15 minutes; off downloads nothing, gives no answer
and keeps `rates.json`. The newest rates held always answer; older than 7
days, the ghost alone adds their date. ISO codes in any case and
`€ $ £ ¥`, before or after one amount; the answer shows the ISO code,
rounded to the minor units (0 for JPY, KRW, ISK) with at least three
significant digits below 1. New rates are used from the next parse and
never re-parse on their own (a re-search resets the selection); only a
change of the switch re-parses (`compass://reparse`: an unchanged query
is not searched again; a conversion ending in `=` that loses its answer
is searched), and an Enter waiting for that parse is dropped rather than
sent to another action or row.

### Christmas look

Christmas look (issue #204, user decisions 2026-12-20): automatic from 22
to 28 December by the local date (`season.rs`), decided in Rust and sent
in `Appearance` (`appearance.rs`; the page only sets `data-season`, and
applies a snapshot only if its `seq` is newer); it follows the date at each
show, not while the window stays open. User decisions 2026-12-23 (issue
#248, replacing lights that stayed still and snow that lay): lights in the
top right corner and a Santa hat on the compass mark, in every view; snow
falls only over an empty bar (no text, no chips) and goes on typing; with
results a snowman stands near the gear. The lights come on bulb after bulb
at each show, then play slow patterns (the first, faster speeds were
rejected), and the bulbs under the pointer flare and swing. Reduced motion:
simply lit, no snow. Nothing runs while the window is hidden, out of season
or with the switch off. Decorations are absolutely placed and never change
a shared size. The Seasonal decorations switch on General (`seasonal`, on by
default) has no live preview. `COMPASS_UI_TODAY` is a test hook only;
check the look with `ui/scripts/window/festive.mjs`.

### Errors and the unreachable service

Errors and the unreachable service (user decisions, 2026-11-21): a service
that cannot be reached is the fatal screen, whatever is typed and even when
apps would match (the launcher has no apps-only answer); the page decides
by the condition's severity and code, never by message text, and a `probe`
uses the existing `Status` request, not a new pipe operation. An invalid
value or a failed search keeps the last valid query's rows, dimmed, with
nothing selected. The footer is the gear and the three actions with the
keys in effect only (buttons since issue #145, enabled exactly when their
key would act at once, `actionTarget`), plus the update button while an
update is ready or available (user decision 2026-12-12). A key another
program or Compass's own hotkey holds only turns its keycaps red; its
message is an error line on its Settings row (General flagged), never a
notification (user decision 2026-12-13, issue #133). The state
of the index is said on Settings' Index status page only, never in the
search or the footer (user decision 2026-12-22, issue #70). Notes about typed flags are info rows above the results,
not options of the list.

### Settings

Settings (user decisions 2026-12-10, issue #23) are a view of the window
at the expanded height, reached only from the gear (the footer's and the
fatal screen's), Ctrl+, in the search and the update button (2026-12-12;
the tray keeps "Open settings file", no Settings item): a
main page of categories, one page each, no footer, Esc up one level. A
page's edits are applied and saved once, when it is left or the window
hides; the theme previews at once and the hotkey applies when recorded.
The settings state belongs to one thread (`compass-settings`,
`shell/preferences.rs`, `settings/editor.rs`) that the UI thread never
waits for; `ui/src/settings.ts` is a pure machine like `search.ts`, with
its scenarios in `ui/scripts/check-settings.ts`. Its Updates page shows
the update state when opened; that is not an announcement. User decisions
2026-12-11: a hand edit of the settings file applies on its own while
Settings is closed (while open, when the page is left); the compass mark
and the window's surface stay put between search and Settings, which
change the way Settings' pages do. User decisions 2026-12-12 (issues
#156, #155): what Settings reports is said inline on its row, with a tone
(success and info in normal text, warning amber, error red) and an icon,
grey unless warning or error; a problem at start that a row can show goes
there, not into a notification (a hotkey fallback or no hotkey at start
stays one), and a developer-level one goes to the log only. A category on
the main page is flagged only for an error (something set is not in
effect), never for a warning. The Updates row has one contextual button
(Check now, its spinner, the download's progress, Install and restart or
the release page). Clear history is a red button that takes a second
click within 3 s. A combination another program holds is found without a
global hook: only a release whose press never reached the page, checked
by a `RegisterHotKey` probe, is reported, it names the combination held
at the release, and recording goes on.

### Index status

Index status (issue #70, user decisions 2026-12-22) is a page of Settings
without settings: the count, a bar of the volumes by count, the chosen one's
facts and its problems, from the existing `Status` request
(`ui/src/indexPage.ts` is its machine, `ui/scripts/check-index.ts` its
scenarios). Yellow marks only what cannot be read, always with an icon; the
rest is grey. Only a drive that is not indexed on purpose shows its own
icon. It asks again by itself only while indexing or unreachable, and then
has Pause refresh. The light on a volume being indexed and the needle of
the mark, turning on the fatal screen, last as long as what they show, with
reduced motion as the only way to stop them.

### Dragging a result out

Dragging a result out (issue #192, user decisions 2026-12-23): file and
folder rows only, after 8 logical px with the button held; copy, move and
link are offered, and Compass never deletes the source (a target that
expects it to ends with a copy). A completed drop is recorded in the
histories like Open, a cancelled drag records nothing; the window closes
when the drop completes or the target takes the foreground. The OLE loop
runs on a resident thread of its own (`drag.rs`, user decision 2026-12-23),
never on the UI thread, where a target slow to take the drop held back every
event until it was done; its input is attached to the window's for the drag
only. The launcher takes no drops.

### The window's keys

The window's keys (Open, Open folder, Copy path) are the settings
`open_key`, `open_folder_key` and `copy_path_key`, parsed and checked only
in `settings/keys.rs` (Rust) and matched by the page by virtual key and
modifiers (`matchKey`). User decisions 2026-12-13 (issue #133): their rows
are on General, under Hotkey, and any combination is allowed except those
that break the search box or that Windows or the window takes first.

### The launcher on Linux

User decisions (2026-12-26, issue #225;
[how it works](compass-ui-linux.md)):
- The launcher adds its hotkey, Super+Alt+Space, to GNOME's own shortcuts at its
  first start, without asking, and says so. Settings change it or remove it.
  (On Windows the default is Alt+Space, which GNOME uses for the window's menu.)
  Other Wayland desktops assign the keys themselves: Compass proposes the same
  ones, and the desktop may ask.
- The service, the command and the launcher are in one package, `compass`.
- The first version has dragging a result out, the desktop's settings pages and
  the notice of a new version. Since issue #310 it [installs it too](#updates-on-linux).
- It had no tray icon, since GNOME has no tray of its own. Changed below.

User decision (2026-12-28, issue #311, replacing "It has no tray icon";
[how it works](compass-ui-linux.md#the-tray-icon)):
- Where the desktop has a tray, Compass has an icon in it, with the click and the menu of Windows. Where
  there is none, nothing changes and nothing is reported, and what the menu offers stays reachable without it.

User decisions (2026-12-28, issue #302;
[how it works](compass-ui-linux.md#the-blur-behind-the-bar)):
- The bar is translucent only where the compositor is known to blur behind it, and
  only while it does; everywhere else it is opaque, since translucency without a blur is
  hard to read. The blur stays inside the bar's round corners.
- The tint over the blur is 80 % of the opaque surface, chosen from screenshots at 55
  to 90 % on condition that the faint text stays clearly readable (85 % otherwise).
- The bar stays an X11 window. A native Wayland one, which other desktops would need for
  their blur, gives up its place and staying on top, and is a decision of its own.

User decision (2026-12-29, issue #309;
[how it works](compass-ui-linux.md#memory-while-hidden)):
- The hidden launcher has WebKit drop its caches, by a short limit on the memory of its own systemd unit, rather
  than leaving that to WebKit, which does it only when the computer's memory is almost full. It is not done where the launcher
  shares its unit.

User decision (2026-12-29, issue #308;
[how it works](compass-ui-linux.md#the-words-of-kdes-modules)):
- Single settings are not results on Linux, since neither GNOME nor KDE tells them to other
  programs. KDE's pages are found by the words of their modules, which name the settings on them.
  No list is kept by hand, and nothing is read out of GNOME Settings' program file, whose format
  is its own.

User decision (2026-12-28, issue #307;
[how it works](compass-ui-linux.md#names-and-file-systems-of-the-disks)):
- In Index status, a location that is a folder and not a mount point, as in a host started in a terminal, is
  named by its path alone, since the label is the disk's, and its details have the file system it is on.

### The window's size and motion

The window grows and shrinks in 150 ms over a page laid out once, at the
taller height, and a collapse keeps the old rows fading under the edge
(`resize.rs`, `App.tsx`; user decisions 2026-11-22, measured in
BENCHMARKS.md). It holds `WM_SIZE` back from wry, so after a change there
or a Tauri or wry upgrade, check it with `ui/scripts/window/resize.mjs`.
Motion is CSS with exact values (docs/architecture/ui.md), no animation
library, apart from the window's own height and fade: what is seen most
often moves least (which is not "never moves": each show fades the whole
window in, 150 ms, natively in `fade.rs`, and a hide keeps Windows' own
fade-out, except during that fade-in, where it is instant; user decisions
2026-12-09, issue #145; check it with
`ui/scripts/window/opening.mjs`), and reduced motion keeps only fades.
On Linux the height moves the same way where there is a compositor, by
[other means](compass-ui-linux.md#the-height) (issue #305).
