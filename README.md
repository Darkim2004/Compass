<p align="center">
  <img src="crates/compass-ui/icons-source.svg" alt="Compass logo" width="120" height="120">
</p>

<h1 align="center">Compass</h1>

<p align="center">
  <strong>Instant file search for Windows</strong>, from the terminal or a hotkey launcher.
</p>

<p align="center">
  <a href="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml"><img src="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4" alt="Platform: Windows 10 and 11">
  <img src="https://img.shields.io/badge/built%20with-Rust-B7410E" alt="Built with Rust">
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#searching">Searching</a> ·
  <a href="#launcher-preview">Launcher</a> ·
  <a href="#building-from-source">Building</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

---

Compass is a fast file finder for Windows. A background service keeps an
index of the file and folder names on your drives (plus their size, dates and
attributes), so a search answers immediately instead of walking the disk
every time.

```powershell
compass report                      # files whose name contains "report", best first
compass '*.pdf' --under 'C:\Work'   # PDF files anywhere below C:\Work
compass repotr                      # tolerates typos: finds "report.docx"
```

- **Instant results:** reads the NTFS master file table and follows the
  change journal, so the index stays current without rescanning.
- **Smart ranking:** exact names, applications and recent files come first,
  and typos are tolerated (`--no-rank` and `--no-fuzzy` turn this off).
- **Rich filters:** extension, kind, size, dates, attributes and folder.
- **Script-friendly:** plain paths, NUL-separated output or JSON, with
  meaningful exit codes.
- **Hotkey launcher (preview):** a search bar that opens files and starts
  applications.

Any local user can search the index, including names of files they cannot
open; opening a file is still governed by normal Windows permissions. Compass
never reads or exposes file contents.

<details>
<summary><strong>Contents</strong></summary>

- [Quick start](#quick-start)
- [Searching](#searching)
- [Option reference](#option-reference)
- [Output and exit codes](#output-and-exit-codes)
- [Checking index status](#checking-index-status)
- [Configuration and management](#configuration-and-management)
- [Building from source](#building-from-source)
- [Launcher (preview)](#launcher-preview)
- [Development](#development)
- [Validation and current limits](#validation-and-current-limits)

</details>

## Quick start

The simplest way is the setup program, `Compass_<version>_x64-setup.exe`
(from the GitHub Releases page, or [built](#building-from-source) with
`scripts\build-installer.ps1`). It installs the service, the `compass` CLI and
the [launcher](#launcher-preview) in `C:\Program Files\Compass` (the folder
cannot be changed), adds that folder to the system `PATH`, starts the service
(every fixed drive with a drive letter is indexed until you write
[`config.json`](#configuration-and-management)), adds a Compass shortcut to
everyone's Start menu and, if "Run Compass" stays ticked, starts the launcher
for you. It needs administrator rights and runs on Windows 10 and 11 (x64);
it installs the WebView2 runtime if it is missing. The setup is not signed
yet, so Windows SmartScreen asks for confirmation before running it.

- **Upgrade** by running a newer setup: the service, the index, the
  configuration and every user's settings are kept. Running launchers are
  closed (the setup asks first) and the new version is started.
- **Updates** come through the launcher (see [Updates](#updates)): it
  downloads a new version in the background and installs it when you choose
  it from its tray menu, which runs the new setup as an upgrade.
- **Uninstall** from Settings > Apps > Installed apps (Compass). It removes
  the service, the programs, the `PATH` entry, the shortcuts and the
  launcher's start-at-login entry of every signed-in user, and keeps the
  index, the configuration and the logs in `%ProgramData%\Compass` and the
  users' launcher settings. Tick **Delete the application data** to also
  delete `%ProgramData%\Compass` and your own launcher settings, history and
  logs (other users' are never touched). A user who was signed out keeps a
  start-at-login entry for a program that no longer exists: Windows skips it
  silently at sign-in and lists it in Startup apps as "We couldn't find this
  app"; reinstalling Compass makes it work again, unless that list has turned
  it off in the meantime.
- **Silently**, from an administrator terminal: `setup.exe /S` installs
  (`/R` also starts the launcher, `/NS` skips the shortcuts), and
  `"C:\Program Files\Compass\uninstall.exe" /S` uninstalls, keeping the data.
- Running the setup over an installation made with `compass service install`
  (below) takes it over, keeping its index and configuration.

An installation made by the setup belongs to it: `compass service install`
and `compass service uninstall` refuse to change it and say to run a newer
setup or to uninstall from Installed apps (exit code 2), while
`compass service start`, `stop` and `compass index rebuild` work as usual.

Without the setup program:

1. [Build](#building-from-source) Compass, or obtain `compass.exe` and
   `compass-service.exe` (keep both files in the same folder, with the
   [launcher](#launcher-preview)'s `compass-ui.exe` if you want it).
2. Open an **administrator** terminal in that folder and run:

   ```powershell
   .\compass.exe service install
   ```

   This copies the programs to `C:\Program Files\Compass`, registers the
   `CompassIndexService` Windows service (automatic start, restarts on
   failure) and starts it. By default every fixed drive with a drive letter is
   indexed. To index only some folders, install with
   `.\compass.exe service install --no-start`, write
   [`config.json`](#configuration-and-management), then run
   `compass service start`.

   It also adds `C:\Program Files\Compass` to the system `PATH`, so `compass`
   works in any terminal you open afterwards (terminals already open keep
   their old `PATH`). Searching does not need administrator rights.
3. Open a new terminal and run `compass status` to see indexing progress. While the first scan is
   running you already get results, but they are flagged as incomplete
   (exit code 3).

> The installed service has been validated end to end on a test machine,
> including a whole drive of about 400,000 files. See
> [Validation and current limits](#validation-and-current-limits).

## Searching

```text
compass [QUERY] [OPTIONS]
compass search [QUERY] [OPTIONS]
```

Running `compass` with no arguments prints the built-in help. `compass search`
is only needed when the query is one of the command words (`service`,
`status`, `index`, `search`): `compass search status` looks for files named
like "status" instead of showing the service status.

**Quote patterns and comparisons in PowerShell**, for example `'*.pdf'` and
`'>10MiB'`; otherwise the shell may interpret `*`, `>` or `<` itself.

### How the query matches a name

The query is compared against the **file or folder name only** (for example
`report.pdf`), not the full path. There are four modes:

| Mode | How to use it | `report` matches | Notes |
| --- | --- | --- | --- |
| Substring and typos (default) | `compass report` | `Report.pdf`, `old_report_v2.txt`, `reprot.txt` | Names containing the query, plus names a few typos away from it (from 3 characters on). Case-insensitive by default; best matches first (see [Ranking](#ranking)). |
| Substring only | `compass report --no-fuzzy` | `Report.pdf`, `old_report_v2.txt` | Only names containing the query as typed. |
| Exact name | `compass report.pdf --exact` | only `report.pdf` / `REPORT.PDF` | The whole name must be equal. |
| Wildcard | `compass 'rep*.pdf'` | `report.pdf`, `rep1.pdf` | Used automatically when the query contains `*`, `?`, `[` or `{`. The pattern must match the **whole** name. |

Typos are tolerated by default only where they make sense: not for a
wildcard pattern, an exact name, or a search without a query, which match as
they always did. Asking for `--fuzzy` explicitly with any of these is an
error.

Wildcard syntax:

| Pattern | Meaning | Example |
| --- | --- | --- |
| `*` | any characters within one name or path segment | `'*.log'` |
| `?` | exactly one character | `'IMG_????.jpg'` |
| `[abc]`, `[a-z]`, `[!0-9]` | one character from (or not from) a set | `'draft[0-9].docx'` |
| `{a,b}` | either alternative | `'*.{jpg,png}'` |
| `**` | any number of folders (only useful with `--path`) | `--path 'C:\Work\**\*.pdf'` |

Fuzzy matching counts *edits*: inserting, deleting or replacing a character,
or swapping two adjacent characters. A name matches if it is within the allowed
number of edits:

- By default the query is compared with the name **without its extension**
  (`repotr` vs `report` from `report.pdf`). If the query contains a dot, the
  full name is compared instead.
- Queries of up to five characters allow 1 edit, longer ones allow 2. Override
  with `--max-edits 0`, `1` or `2`.
- Results are ranked (see [Ranking](#ranking)); with `--no-rank --fuzzy`
  they are sorted by number of edits, then by name, then by path.
- Fuzzy queries cannot contain wildcards and cannot be combined with `--exact`.

### Ranking

By default the search looks at every match and returns the best ones first,
so `--limit` keeps the best results instead of the first. With `--no-rank`,
results come in index order and a search stops at `--limit`, which is faster
when any match will do. `--rank` is still accepted and changes nothing.

Match quality comes first, best to worst: the whole name or its name without
extension equals the query (`discord` finds `Discord.exe`), the name starts
with the query, the query starts a word (after a character that is not a letter
or digit, or at a camelCase hump), one typo (not with `--no-fuzzy`), a plain
substring, two or more typos. A name equal to the query and a name whose stem
equals it are one tier. So is an application (`.exe`, `.lnk`, `.appref-ms`)
whose name without extension ends with the query at a word start: `chrome`
finds `Google Chrome.lnk` and `terminal` finds `WindowsTerminal.exe` in the
top tier, but `notepad` does not put `Notepad++.lnk` there. Queries that are not
literal text (no query, or a wildcard) put every match in one tier.

Within a tier, results are ordered by adjustments that never outweigh a better
tier:

- applications rank higher, much more so under a `Start Menu\Programs` folder,
  so the shortcut in the Start Menu and then the program come before a folder
  with the same name; a file whose full name is the query gets a small extra
  bonus over one whose stem is (`disc` before `disc.iso`);
- recently modified files rank higher (the bonus fades over a year); folders
  get no recency bonus, since a folder's time changes with its contents;
- deeper paths rank lower, as do hidden and system entries and anything under
  noisy folders (`\Windows\WinSxS`, `\Windows\SysWOW64`, `\Windows\Installer`,
  `\Windows\Temp`, `\Windows\ServiceProfiles`,
  `\Windows\System32\config\systemprofile`, `\Windows\SoftwareDistribution`,
  `\Users\Default`, a profile's `Microsoft\Windows\Recent` and
  `Microsoft\Windows\WinX`, `$Recycle.Bin`, `\AppData\Local\Temp`,
  `node_modules`, `.git`, `target`).

`--limit` keeps exactly the best results: every adjustment, the Start Menu
bonus and the noisy-folder penalty included, counts before a match is kept or
dropped, so a flood of equal or noisy matches cannot push a better one out.

Remaining ties go to the shorter name, then the shallower path (fewer
components), then the order of the index.

A ranked fuzzy search also matches names that merely contain the query,
because unranked fuzzy matching (`--no-rank --fuzzy`) compares whole names
without extension, so `disc` would miss `Discord` (three edits away). A name
matches if it contains the query or is within the edit limit. Ranked, a query
is fuzzy only from three characters on; a shorter one matches as a plain
substring, because one edit away from one or two characters is nearly every
short name. `--no-rank --fuzzy` has no such minimum. For the same reason
`--no-rank` also turns the default typo tolerance off: `--no-rank` alone
gives plain substring matches in index order.

`rank` is an optional field of the request (`SearchRequest.rank`, default
`false`), so it was a backward-compatible addition: older clients are
unaffected, and an older service ignores the field. Ranking and fuzzy
matching are the CLI's defaults, not the request's.

### Filters

Filters narrow the results further. Every filter you give must be satisfied
(they combine with AND); the only exception is the list of extensions in
`--type`, where any one of them is enough (OR). You can omit the query and use
only filters, e.g. `compass --type iso --size '>1GiB'`.

**Location**

- `--under DIR` (alias `--in`) keeps only entries inside `DIR` (at any
  depth). A relative path is resolved against the current directory, so
  `compass notes --under .` searches the current folder. A leading `~` is your
  profile folder (`--under ~\Documents`); for a folder literally named `~`,
  write `.\~`.
- `--path PATTERN` matches the **full path**. Without wildcards it is a
  substring test (`--path 'Projects\2026'`); with wildcards the pattern must
  match the whole path, and `*` does not cross a `\`, so use `**` for "any
  folders" (`--path 'C:\Work\**\draft*'`). `\` and `/` are interchangeable.

**Kind** — `--kind file` (default), `--kind dir` (or `folder`), or
`--kind any`. Folders are **not** returned unless you ask for `dir` or `any`.
A kind can also be a category of files, which stands for its extensions:

| Category | Extensions |
| --- | --- |
| `app` | exe, lnk, appref-ms |
| `image` | jpg, jpeg, png, gif, bmp, webp, tif, tiff, heic, heif, avif, svg, ico, psd, raw, dng, cr2, nef, arw |
| `video` | mp4, mkv, avi, mov, wmv, webm, m4v, mpg, mpeg, flv, 3gp, m2ts |
| `audio` | mp3, wav, flac, aac, m4a, ogg, opus, wma, aiff, mid, midi |
| `document` | pdf, doc, docx, odt, rtf, txt, md, xls, xlsx, ods, csv, ppt, pptx, odp, epub |
| `archive` | zip, rar, 7z, tar, gz, tgz, bz2, xz, zst, iso, cab |
| `code` | rs, c, h, cpp, hpp, cc, cs, java, kt, go, py, js, mjs, ts, tsx, jsx, rb, php, swift, sh, ps1, bat, cmd, lua, sql, html, css, json, toml, yaml, yml, xml |

A category combined with `--type` keeps only the extensions in both, like any
two filters: `--kind image --type png,pdf` finds PNG files, and a note on
standard error says `pdf` was left out. When they have no extension in
common (`--kind image --type pdf`), nothing can match: Compass says so on
standard error and exits with code 1 without asking the service.

**Type (extensions)** — `--type pdf,docx` (comma-separated, leading dot
optional, case-insensitive by default). `--ext` is an alias. Files without an
extension never match. A value made only of `file`, `dir` or `any` is refused
(see [Changed 2026-11-14](#changed-2026-11-14)); `--type .dir` still asks for
the extension `.dir`.

**Size** — `--size EXPR`, where `EXPR` is an optional comparison followed by a
number and an optional unit:

| Part | Accepted values |
| --- | --- |
| Comparison | `>`, `>=`, `<`, `<=`, `=`, `!=` (none means `=`) |
| Number | whole or decimal, e.g. `10`, `1.5` |
| Decimal units | `B`/`bytes`, `KB`/`K` (1000), `MB`/`M`, `GB`/`G`, `TB`/`T` |
| Binary units | `KiB`/`Ki` (1024), `MiB`/`Mi`, `GiB`/`Gi`, `TiB`/`Ti` |

Units are case-insensitive; no unit means bytes. Examples: `'>10MiB'`,
`'<=500KB'`, `'1.5GB'`. Folder sizes are not known, so a size filter never
matches a folder.

**Dates** — `--created EXPR` and `--modified EXPR` take the same comparisons
followed by either a calendar date `YYYY-MM-DD` (in local time) or a full
RFC 3339 timestamp such as `2026-03-01T14:30:00+01:00`. A calendar date stands
for the whole day:

| Expression | Matches |
| --- | --- |
| `2026-01-15` or `=2026-01-15` | any time on 15 January 2026 |
| `'>=2026-01-15'` | from the start of 15 January onward |
| `'>2026-01-15'` | from 16 January onward |
| `'<2026-01-15'` | up to the end of 14 January |
| `'<=2026-01-15'` | up to the end of 15 January |
| `'!=2026-01-15'` | any day except 15 January |

Relative dates count local calendar days, today included:

| Expression | Matches |
| --- | --- |
| `today`, `yesterday` | that whole day |
| `7d` | the last 7 days: today and the 6 before it |
| `2w` | the last 14 days |
| `3m` | from the same day 3 months ago (the month's last day if it is shorter) |

Each date option can be given only once, so a range such as "during
January" cannot be written as two `--modified` bounds; for a single day use
`--modified 2026-01-15`, otherwise use one bound and filter the `--json`
timestamps yourself.

**Attributes** — `--attr LIST` (alias `--attributes`), a comma-separated list of Windows attributes.
Prefix a name with `!` (or `-`) to require that the attribute is *not* set.
All listed conditions must hold.

| Name (aliases) | Meaning |
| --- | --- |
| `hidden` (`h`) | hidden attribute set, **or** the name starts with a dot |
| `system` (`s`) | system file |
| `readonly` (`read-only`, `ro`) | read-only |
| `archive` (`a`) | archive bit set |
| `reparse` (`reparse-point`, `symlink`) | symbolic link, junction or other reparse point |
| `directory` (`dir`) | is a folder |

Example: `--attr '!hidden,!system'` hides hidden and system entries.

**Case** — `--case-sensitive` (alias `--case`) makes the query, `--path`, `--under` and
`--type` comparisons case-sensitive. Windows itself treats names
case-insensitively, so this is rarely needed.

**Unknown metadata never matches.** If Compass could not read a file's size or
dates (for example while the index is still being enriched), that file is
excluded by any size or date filter rather than treated as zero.

### Examples

```powershell
compass budget                                     # names containing "budget", best first
compass budget --kind any                          # ...including folders
compass report.pdf --exact                         # exactly this name
compass '*.{jpg,png}' --under 'D:\Photos'          # images under D:\Photos
compass --kind video --size '>1GiB'                # large videos anywhere
compass --path 'C:\Work\**\draft*' --modified '>=2026-01-01'
compass invoice --modified 7d --type pdf           # PDFs changed in the last 7 days
compass --kind dir --under 'C:\Work' --limit 20    # 20 folders in C:\Work
compass --attr hidden --under ~                    # hidden files in your profile
compass setings --max-edits 1                      # finds "settings.json"
compass discord --kind any --limit 5               # the 5 best matches, apps first
compass budget --no-rank --no-fuzzy                # as before 2026-11-19: index order, no typos
compass '*.log' --json                             # paths plus size, dates, attributes
```

### Changed 2026-11-19

Searches are ranked and tolerate typos by default, as in the launcher:

- `--rank` is the default; `--no-rank` gives index order, stopping at
  `--limit`.
- Typos are tolerated by default for plain query text; `--no-fuzzy` turns
  this off. `--no-rank` also turns it off, so `--no-rank` alone is the old
  default. `--fuzzy` is still accepted: with `--no-rank` it is the old
  `--fuzzy`.
- A match a few typos away now counts as a match, so a search that used to
  exit with 1 (no match) may now exit with 0. `--no-rank --no-fuzzy` gives
  the old results.
- Giving `--fuzzy` with `--no-fuzzy`, or `--rank` with `--no-rank`, is an
  error, like any option given twice.
- New: the aliases `--in`, `--case` and `--attributes`; `--kind folder` and
  file categories; relative dates; `~` in `--under`.
- The request sent to the service is unchanged (`rank` and `fuzzy` are
  fields it already had), so older services work with the new CLI.

### Changed 2026-11-14

The two flags that described a file's kind and its extension were renamed:

- `--type LIST` now takes extensions (`--type pdf,docx`); `--ext` remains as
  an alias.
- The old `--type file|dir|any` is now `--kind file|dir|any` (default `file`,
  unchanged).
- A `--type` (or `--ext`) value made only of `file`, `dir` or `any` is
  refused with exit code 2 and a hint naming `--kind`, so an old command line
  fails loudly instead of searching for the wrong thing. `--type .dir` still
  asks for the extension `.dir`.
- The JSON fields of the request (`kind`, `extensions`) are unchanged, so the
  protocol and older services are unaffected.

## Option reference

The CLI turns its options into a `SearchRequest` (defined in `compass-core`),
which is sent to the service. The table lists every field.

| CLI option | `SearchRequest` field | Accepted values | Default |
| --- | --- | --- | --- |
| `QUERY` (positional) | `query` | text, wildcard pattern, or fuzzy text | none (match every name) |
| `--path PATTERN` | `path` | full-path substring or wildcard pattern | none |
| `--under DIR` (alias `--in`) | `under` | directory path, absolute or relative; a leading `~` is your profile folder | none (all indexed roots) |
| `--exact` | `exact` | flag; cannot be used with `--fuzzy` | off |
| `--case-sensitive` (alias `--case`) | `case_sensitive` | flag | off (case-insensitive) |
| `--fuzzy`, `--no-fuzzy` | `fuzzy` | flags; tolerate typos, or not. An explicit `--fuzzy` requires a query without wildcards | on for ranked plain text; off for a wildcard, `--exact`, no query or `--no-rank` |
| `--max-edits N` | `max_edits` | `0`, `1`, `2`; requires fuzzy matching | 1 for queries of ≤5 characters, else 2 |
| `--type LIST` (alias `--ext`) | `extensions` | comma-separated, e.g. `pdf,docx` | none (any extension) |
| `--size EXPR` | `size` | e.g. `'>10MiB'`, `'<=500KB'` | none |
| `--created EXPR` | `created` | e.g. `'>=2026-01-01'`, RFC 3339 timestamp, `today`, `yesterday`, `7d`, `2w`, `3m` | none |
| `--modified EXPR` | `modified` | as `--created` | none |
| `--kind KIND` | `kind` (and `extensions` for a category) | `file`, `dir` (or `folder`), `any`, or a category: `app`, `image`, `video`, `audio`, `document`, `archive`, `code` | `file` |
| `--attr LIST` (alias `--attributes`) | `attributes` | `hidden`, `system`, `readonly`, `archive`, `reparse`, `directory`, each optionally prefixed with `!` | none |
| `--limit N` | `limit` | maximum number of results | unlimited |
| `--rank`, `--no-rank` | `rank` | flags; best matches first, or index order (see [Ranking](#ranking)) | ranked |

Output options (not part of `SearchRequest`):

| CLI option | Effect |
| --- | --- |
| `--json` | print the full response as JSON (see below) |
| `--print0` | separate paths with NUL characters instead of newlines; cannot be combined with `--json` |
| `--help`, `--version` | show help or version |

Requests are validated before they are sent, so a mistake such as
`--size '>10XB'` or `--max-edits 1` with `--no-fuzzy` is reported immediately
with exit code 2.

## Output and exit codes

By default Compass prints one absolute path per line, best match first. With
`--no-rank` results are listed in index order, not alphabetically, and with
`--no-rank --fuzzy` by edit distance. Control
characters in paths are escaped (`\n`, `\r`, `\x1b`) so they cannot disturb
the terminal; use `--print0` or `--json` when you need the raw path. Warnings
(for example while the first scan is still running) go to standard error, so they do not
mix with the paths.

`--json` prints a single object:

```json
{
  "entries": [
    {
      "path": "C:\\Work\\report.pdf",
      "name": "report.pdf",
      "size": 482113,
      "created": 1767225600,
      "modified": 1769904000,
      "is_dir": false,
      "attributes": 32
    }
  ],
  "complete": true,
  "warnings": [],
  "indexing": false,
  "conditions": []
}
```

| Field | Meaning |
| --- | --- |
| `path`, `name` | full path and file name |
| `size` | size in bytes, or `null` if unknown (always `null` for folders) |
| `created`, `modified` | Unix timestamps in seconds (UTC), or `null` if unknown |
| `is_dir` | `true` for folders |
| `attributes` | Windows attribute bits: 1 read-only, 2 hidden, 4 system, 16 directory, 32 archive, 1024 reparse point |
| `complete` | `false` if the index might be missing files (still scanning, or an error is pending) |
| `warnings` | the messages of `conditions`, human-readable, for scripts written before conditions existed |
| `indexing` | `true` while the index is still changing on its own (a scan, loading the cache, catching up after a restart); an incomplete reply that is not indexing has a gap that asking again will not fill |
| `conditions` | what the service reports, each with a `severity` (`info`, `warning`, `error`), a stable `code` such as `scan.access_denied`, a `message`, the `path` when one path is the cause, and a `count` for a condition that stands for several. Scripts should branch on `severity` and `code`, never on the message |

Conditions are listed most severe first; the service bounds the list (at most
eight of one code and severity, then one that says how many more, and 32 in
all). An `info` condition is shown but never makes the index incomplete, and
neither does a problem saving the index to disk. The codes and what raises
them are in [ARCHITECTURE.md §8.1](docs/ARCHITECTURE.md#81-conditions).

Exit codes, useful in scripts:

| Code | Meaning |
| --- | --- |
| 0 | at least one match, index complete |
| 1 | no matches, index complete |
| 2 | error (invalid option, service not running, ...) |
| 3 | the index is incomplete; the results printed may be missing some files. This takes precedence over 0 and 1. |

## Checking index status

`compass status` prints a JSON summary of the service, one object with these
fields, so a script can read `(compass status | ConvertFrom-Json).complete`:

| Field | Meaning |
| --- | --- |
| `indexed_entries` | number of files and folders in the index |
| `complete` | whether the index currently covers everything (same meaning as in search results) |
| `last_full_scan_unix` | when the last full scan (of every drive) finished (Unix seconds) |
| `last_update_unix` | when the index last changed, including live updates and scans of one drive (Unix seconds) |
| `scan_in_progress` | `true` while a scan is running, of every drive or of some |
| `indexing` | `true` while the index is still changing on its own (as in search results) |
| `warnings` | the messages of `conditions` |
| `conditions` | open problems and notes, e.g. inaccessible folders or skipped names, each with a `severity`, a `code`, a `message`, and sometimes a `path` and a `count` (as in search results, see [ARCHITECTURE.md §8.1](docs/ARCHITECTURE.md#81-conditions)) |
| `last_rescan_reason` | why the most recent recovery rescan happened, if any (informational) |

`compass status` also reads the version of the latest release from GitHub
while it waits for the service, for at most 2 seconds, and when it is newer
than the CLI adds an `info` condition with the code `update.available`, whose
message names the version and its release page. It never changes `complete`
or the exit code, and a check that fails or takes longer says nothing. Set
`COMPASS_NO_UPDATE_CHECK` (to anything) to skip it. The CLI does not install
anything; the [launcher](#updates) does.

The index updates itself as files change. The installed service scans a drive
once, when it is first started; after that it follows the drive's change
journal, and a restart picks up from where it stopped, including whatever
changed in between, without scanning again. A fixed NTFS drive that has no
change journal gets one, created by the service during that first scan (see
`create_journals`), and is followed through it from then on. It scans a
drive again by itself when it has to: the roots or exclusions on that drive changed, its journal
was replaced or no longer reaches back far enough, or something on it could
not be read or placed (a check every 15 minutes, while that is so). Each
drive is scanned on its own: the others keep their results, and what changed
on them during the scan is read from their journals once it ends. Folders it
is denied access to are
not a reason, since a scan cannot read them until the permissions change:
the service remembers them across restarts, reads just those folders again
an hour after it first sees them, then daily, and until they can be read,
results are reported as incomplete. Drives and folders it can only watch (a
drive without a change journal, such as an exFAT one, or everything in
foreground mode) are rescanned at every start and every 15 minutes. If results ever look
wrong, an administrator can force a fresh scan with `compass index rebuild`.

## Configuration and management

The service stores its database and configuration under
`%ProgramData%\Compass`, writable only by administrators and SYSTEM. To choose
which drives or folders are indexed, or to skip some subtrees, create
`config.json` there:

```json
{
  "roots": ["C:\\", "D:\\"],
  "exclusions": ["C:\\BuildCache"]
}
```

- `roots`: folders or drives to index. Without this file, every fixed drive
  with a drive letter is indexed (network shares, removable drives and volumes
  mounted without a letter are not). The service notices within a few seconds
  when such a drive is connected or removed while it runs: a drive that is
  connected is scanned, and one that is removed leaves the results, without a
  warning. An NTFS drive with a change journal is kept on disk when it is
  removed (in `%ProgramData%\Compass\parked`, for 30 days and 500 MiB at
  most, oldest first), so when it comes back, on its letter or another
  where the configured roots and exclusions are the same, it is brought up
  to date from its journal instead of scanned again. A drive is told apart
  by its volume GUID and serial, not its letter: another drive on a
  letter, or the same drive formatted again, is scanned. After a restart, a
  drive has results once it is brought up to date from its journal, or, when
  it is scanned, once its scan has read its names (on NTFS, before their
  sizes and dates are read); nothing older is shown meanwhile. A listed root
  whose drive is not connected is left out with the warning
  `scan.drive_missing`, so `compass` exits with 3 until the drive is back;
  it is scanned as soon as it is. A drive the service watches (one without
  a change journal, such as an exFAT stick) can be safely removed while the
  service runs: the service lets go of it when Windows asks. A removal
  that comes while the service is reading that drive (a scan of it) is
  still refused; try again once the scan is done. The same goes for a
  listed folder that is a link to another drive.
- `exclusions`: subtrees that are never indexed.
- `create_journals` (default `true`; `false` turns it off): when a fixed NTFS
  drive has no change journal, the service creates one during that drive's
  scan, so the drive is followed through it and resumed at the next start
  instead of being scanned again at every start. It does so only for a fixed
  NTFS drive that is not read-only, never for a removable drive, and not for
  a drive with a configured root that is a junction or a mounted folder,
  or lies under one. It asks for a journal of 32 MiB with an 8 MiB allocation
  delta. Windows may make it smaller on a small drive: in our tests a 4 GB
  drive got 2 MiB and a 12 GB one 4 MiB, while drives of 64 GB and more got
  32 MiB. The sizes it gave are reported. An existing journal is never
  changed. A journal
  deleted while the service runs is created again at that drive's next scan,
  which the deletion causes. A created journal is reported in `compass
  status` as the info condition `scan.journal_created` until that drive is
  scanned again. With `false`, such drives are walked and watched, and rescanned
  at every start and every 15 minutes, as an exFAT drive is.

Restart the service after editing the file. Management commands need an
administrator terminal:

| Command | Effect |
| --- | --- |
| `compass service install` | install, configure and start the service, and add `C:\Program Files\Compass` to the system `PATH`; the CLI and the [launcher](#launcher-preview) are installed too when they are beside it |
| `compass service install --no-start` | install and configure, but do not start, so you can write `config.json` first (it still starts automatically at the next boot) |
| `compass service start` / `stop` | start or stop the service |
| `compass service uninstall` | remove the service; the programs in `C:\Program Files\Compass` (and their `PATH` entry) and the data in `%ProgramData%\Compass` (index, configuration, logs) are kept |
| `compass service uninstall --purge` | remove the service, the programs, their `PATH` entry and all its data; close the running launchers and remove their start-at-login entry for every signed-in user; delete your own launcher settings, history and logs (other users' are kept) |
| `compass index rebuild` | discard the current index and rescan everything; it prints ``Rebuild started; `compass status` shows its progress.`` once the service has accepted it |
| `compass status` | show index status (no elevation needed) |

Run from a terminal without administrator rights, a `compass service` command
does nothing and says that administrator rights are required (exit code 2):
open the terminal with "Run as administrator" and run it again. `start` and
`stop` fail when the service is not installed; `uninstall` then succeeds and
says the service is not installed (with `--purge`, it still removes the
programs and data).

If you run `uninstall --purge` with the installed `compass.exe` itself, that
file is still running and cannot be deleted. It is moved to your temporary
folder and Windows deletes it at the next restart.

Security notes: the service listens only on a local named pipe; it serves
searches, status and (for administrators) rebuilds, and nothing else. Names of
files in restricted folders may appear in results, but no file contents are
exposed. The CLI refuses to talk to a pipe not owned by SYSTEM or
Administrators, so another program cannot pose as the service.

The service logs to `%ProgramData%\Compass\logs\service.log` (readable by
administrators; about 1 MB, with one older copy kept as `service.log.1`). A
line is the time, a level (`INFO`, `WARN`, `ERROR` or `FATAL`), the code of the
condition it reports when it reports one, and the message, so the log says
what `compass status` says. Files whose names are not valid Unicode are
skipped and mentioned in `compass status` conditions (severity `info`), but do
not make results incomplete.

If the service stops because it cannot start or serve, it logs a `FATAL` line
and the Service Control Manager records a service-specific exit code, which
Event Viewer shows without opening the log:

| Exit code | Cause | Code in the log |
| --- | --- | --- |
| 1 | any other failure | `host.failed` |
| 2 | the data directory `%ProgramData%\Compass` cannot be created or protected | `host.data_directory` |
| 3 | `config.json` cannot be read or is invalid | `host.configuration` |
| 4 | the pipe cannot be served, for example another process already owns its name | `host.pipe` |

Windows restarts the service after a failure (after 5 s, then 30 s).

## Building from source

Install stable Rust with the Windows MSVC toolchain and Visual Studio C++ Build
Tools, then:

```powershell
cargo build --workspace --release
cargo test --workspace
```

Both executables are produced in `target\release`. The optional
workspace-local GNU toolchain can be selected with `. .\scripts\dev-env.ps1` in
a PowerShell session that permits local scripts.

The setup program needs the MSVC toolchain and Node.js 24 as well. From the
repository root:

```powershell
cd ui; npm ci; cd ..
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

It builds the three programs in release mode and writes
`target\release\bundle\nsis\Compass_<version>_x64-setup.exe` (Tauri's CLI
downloads NSIS the first time). `-TargetDir <folder>` builds elsewhere, for
example while a launcher runs from `target\release`.

## Launcher (preview)

`compass-ui` is a graphical launcher (Windows only, built with Tauri). It is a
resident, hidden search bar that a global hotkey shows centred on the monitor
under the cursor, about a fifth down from the top. It searches through the
Compass service, so the service must be running (installed, or a foreground
host on the same pipe). The hotkey toggles the bar; Esc clears the text, then
hides it; it also hides when it loses focus. A tray icon (Show, Open settings
file, Clear history, Check for updates, Quit) is the way back in, and a second launch just shows the bar. On
Windows 11 the bar has an Acrylic background; on Windows 10 it is a solid
colour.

Type to search. The search is ranked and covers files and folders, with the
best match first (exact names, then prefixes and word starts; applications
and their Start Menu shortcuts get a bonus). From 3 characters it also tolerates typos, so `notpead` finds
`notepad.exe`; a query with `*`, `?`, `[` or `{` is a wildcard pattern and is
matched as typed. The window opens below the bar as soon as there is text and
shows up to 8 rows; the list scrolls up to `limit` results. Each row has the
file's icon, its name, its folder and its type (Application, PDF, Folder and
so on); applications and shortcuts are shown without `.exe`, `.lnk`, `.url` or
`.appref-ms`, as in the Start menu. Hidden and system files are dimmed.

### Filters in the bar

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

| Key | Action |
| --- | --- |
| Tab | accept the suggestion, or make the flag being typed a chip |
| Up / Down, PgUp / PgDn | move the selection (the mouse also selects a row when it moves over it) |
| Enter, or a click | open the selected item, as a double click in Explorer would |
| Ctrl+Enter | open its folder in Explorer with the item selected |
| Ctrl+Shift+C | copy its path (Ctrl+C stays a text copy in the box) |
| Esc | clear the text and the chips; on an empty box, hide the bar |

An action that works hides the bar. One that fails (the file has just been
deleted, say) leaves it open with the reason in an error row, which goes away with
the next query. Enter pressed before the results arrive opens the first one
when they do, unless you move the selection or change the text first.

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

The footer has a gear that opens the settings file, and the keys above. It
does not report the state of the index: nothing in the window says that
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
the results return without retyping once it answers. Settings are reachable
from the tray's "Open settings file" there.

To build it you need Node.js 24 in addition to Rust. From the repository
root:

```powershell
cd ui; npm ci; cd ..
ui\node_modules\.bin\tauri build --no-bundle
```

This writes `target\release\compass-ui.exe`. [DEVELOPMENT.md](DEVELOPMENT.md)
has the development run and the details. The setup program installs it (see
[Quick start](#quick-start)); without it, put it beside `compass.exe` and
`compass-service.exe` and run `compass service install`, which copies it to
`C:\Program Files\Compass` with them. Each user starts it once (from the
Start menu's Compass entry, which the setup adds, or
`C:\Program Files\Compass\compass-ui.exe`); from then on it starts at their
login, hidden in the tray, unless `autostart` is `false`.

Settings are in `%APPDATA%\Compass\ui-settings.json`, created with the
defaults on first start. Changes apply at the next start. A missing or invalid
field takes its default and is reported in a notification.

The launcher keeps a log in `%LOCALAPPDATA%\Compass\logs\compass-ui.log`
(about 1 MiB, with one older copy as `compass-ui.log.1`): its start, the
notifications it showed, when the service stopped or started answering, and
actions that failed, with their paths. It never records what you type.

The launcher's history, `%LOCALAPPDATA%\Compass\ui-history.json`, is a
separate file: it keeps the values you used with `:type`, `:kind` and `:in`,
each with how often and when it was last used, so that completion offers them
first. A value is recorded when you open, show or copy a result of a search
that used it, not as you type. It keeps at most 200 values per flag, dropping
the least used first. The tray's "Clear history" deletes it (so does deleting
the file), and the `history` setting turns it off.

| Field | Default | Meaning |
| --- | --- | --- |
| `hotkey` | `"Alt+Space"` | Shortcut that shows the bar, such as `Ctrl+Shift+K`; `Win` is accepted for the Windows key. If it cannot be registered, `Win+Alt+Space` and then `Ctrl+Alt+Space` are tried, and a notification says which is active. |
| `theme` | `"system"` | `"system"` follows Windows; `"light"` or `"dark"` forces one. |
| `limit` | `50` | Results asked of the service per search, 1 to 200 (a larger value becomes 200 and is reported). |
| `autostart` | `true` | Start at your login, hidden in the tray. It applies to your account only, and only to an installed copy (under `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). If you switch Compass off in Task Manager's or Settings' startup apps, it stays off; `false` removes the entry. |
| `fuzzy` | `true` | Tolerate typos in plain query text of 3 characters or more. `false` matches only the typed text. `:fuzzy` and `:no-fuzzy` override it for one search. |
| `history` | `true` | Remember the values used with `:type`, `:kind` and `:in`, to suggest them first. `false` neither records nor reads the history, and leaves its file alone. |
| `updates` | `true` | Check for a new version a minute after the launcher starts and then daily, and download it in the background (an installed copy only). `false` checks only when you choose "Check for updates" in the tray. See [Updates](#updates). |

### Updates

The launcher looks for a new version in the latest GitHub Release: a
minute after it starts and about once a day while it runs (the `updates`
setting), and whenever you choose **Check for updates** in its tray menu.
Nothing is installed without you choosing it.

- In a copy installed by the setup program, a new version is downloaded in
  the background, and its signature is checked against the key built into
  the launcher. A notification says it is ready, and the tray item becomes
  **Install Compass x.y.z and restart**. Choosing it runs the new setup as an
  upgrade, which normally shows only its progress: Windows asks for
  administrator rights (a standard user is asked for an administrator's
  password), the launcher closes, and the setup keeps the service, the
  index, the configuration and every user's settings and startup entries,
  as a manual upgrade does, then starts the launcher again. If you decline
  the prompt, nothing changes and the item stays. If another program holds
  one of Compass's files open (a terminal running `compass`), the setup asks
  to retry or cancel; after a cancel the service and the launcher start
  again and the update is offered again. A downloaded update waits
  in `%LOCALAPPDATA%\Compass\updates` until it is installed or superseded.
- A copy installed with `compass service install`, or one run from a build,
  is not updated in place: the notification says a new version exists, and
  the tray item **Download Compass x.y.z** opens its release page.
- An automatic check that fails (no network, for example) is only logged and
  tried again the next day; one you asked for says why in a notification.
  A version older than the running one is never offered.
- If an update fails while it installs (a file in use, for example), the
  setup starts the service and the launcher again, which then shows its
  search bar. Files it had already replaced stay replaced, so the launcher
  offers the same update again until it has been installed completely.

The launcher's log records each check and its result. For testing an upgrade
against a feed of test builds, `COMPASS_UPDATE_FEED` names another feed; the
update it offers must still be signed with the key built into the launcher.

## Development

[DEVELOPMENT.md](DEVELOPMENT.md) covers setting up a machine, the build and
test loop, running the indexer in your terminal (foreground mode, no
installation needed), testing the installed service safely on a disposable
machine, and checklists for common changes. [ARCHITECTURE.md](docs/ARCHITECTURE.md)
explains how every piece works, [CONTRIBUTING.md](CONTRIBUTING.md) explains how
to report issues and submit changes, and
[CODING_STANDARDS.md](docs/CODING_STANDARDS.md) gives the coding conventions.
Planned work, including Linux service support and content search, is tracked
in the [GitHub issues](https://github.com/Darkim2004/Compass/issues).

## Validation and current limits

CI runs formatting, Clippy (warnings denied), the whole test suite and an
end-to-end smoke test on Windows, the core tests on Ubuntu, and the launcher
page's checks. A few tests are run by hand, because they need an
administrator, a real volume, a long benchmark, this machine's Start menu or
the clipboard (see [DEVELOPMENT.md](DEVELOPMENT.md#5-tests)). On Linux
(checked in WSL), the service crate also passes Clippy and its portable tests.
The foreground smoke test covers search, fuzzy matching, filters, creation,
directory rename, deletion and restart reconciliation.

The installed service was validated by hand on a disposable Windows 11 VM,
first with one small folder and then with the whole C: drive (about 400,000
files; see [BENCHMARKS.md](docs/BENCHMARKS.md) for the measurements). The
latest change to the index (one namespace for searching and for following the
journal, and a store that is saved differentially) was tested and measured on
the same VM afterwards: scans, searches, live updates, directory moves,
restarts and the live NTFS tests were repeated on it (see BENCHMARKS.md), but
not a real reboot, the damaged-database cases, or the standard-account checks,
which date from the previous build. Overall the VM checks were:

- install (with and without `--no-start`) and a scan through the NTFS MFT and
  change journal: names searchable after 2 seconds, a complete
  index after about 10 (510,000 files);
- live updates from the journal within about 2 seconds, including bursts of
  10,000 files and directory moves into, within and out of indexed folders;
- stop and start (complete again in about 1.4 seconds, with the changes made
  while it was stopped, and identical to a rebuilt index), automatic restart
  after crashes, automatic start after a reboot, and `compass index rebuild`;
- a damaged or newer-version database (set aside as `index.db.bad` and
  rebuilt) and one that cannot be opened (left alone and retried);
- searching from a standard account, while rebuilding and service management
  are refused;
- recovery when the drive's change journal is deleted and recreated, while
  running or while stopped;
- uninstall, with and without `--purge`.

The setup program and the launcher's installation (version 1.0.0's code,
built as test versions 0.1.0 and 0.1.1) were checked on the same Windows 11
VM: a silent and a graphical install (the fixed folder, "Run Compass"
starting the launcher unelevated, the desktop shortcut box), taking over an
installation made with `compass service install` (index resumed), a silent
upgrade and a graphical one through "Uninstall before installing" (service,
index and start-at-login entry kept), uninstalling with and without "Delete
the application data", the CLI's refusals, the Start menu entry's
AppUserModelID and a notification shown as "Compass", the start-at-login entry
written under `HKCU` only (also by an elevated launcher), and what a leftover
entry does at sign-in and after a reinstall. Windows 10 has not been tested
yet.

Files with several names (hard links, which Windows uses for most files in
`C:\Windows\System32`) are found under every name and kept up to date as
names are added, renamed or removed, and a change made through one name
updates the size and date shown under all of them. One limitation concerns
sizes: a file that a program keeps open while writing to it (a log, a
database, a virtual disk) shows the size it had when it was last closed,
until it is closed again or the index is rebuilt. The index stores each
folder name once and rebuilds paths only for results, and it also serves as
the namespace the change journal is followed in, so no name is kept twice. It
needs about 180 bytes per entry, the namespace included: on a drive with
510,000 files the service uses about 110 MiB of memory in all (see
[BENCHMARKS.md](docs/BENCHMARKS.md#one-index-for-searching-and-for-the-journal-differential-saves-2026-11-11)).

The live NTFS check can be run from an administrator terminal on an NTFS
drive; it creates and removes its own temporary files:

```powershell
cargo test -p compass-windows live_ntfs -- --ignored --nocapture
```

The database identifies entries by normalized path, and keeps each drive's
file-ID graph (every name of every file) and change-journal position beside
them, saved together with the entries they describe; that is what a restart
resumes from. After a full scan only the rows that changed are written. Nothing rescans a healthy drive, so the index is as right as
following the journal made it.
Fixed drives with drive letters are discovered automatically, also while the
service runs. Native filenames
that cannot be represented as Unicode are skipped with coverage warnings. These
are v0.1 limitations to address before treating the index as a complete
catalogue of every possible Windows filename. See
[BENCHMARKS.md](docs/BENCHMARKS.md) for measured query latency and memory-estimate
limits.

## Acknowledgements

Fuzzy filename search (`--fuzzy`) measures the optimal string alignment
(restricted Damerau-Levenshtein) distance with the bit-parallel algorithm of
Heikki Hyyrö, from
[Bit-parallel approximate string matching algorithms with transposition](https://researchportal.tuni.fi/en/publications/bit-parallel-approximate-string-matching-algorithms-with-transpos/).
Many thanks to the author for such elegant work.
