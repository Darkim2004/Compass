# Compass CLI reference

Use `compass` in a terminal or in scripts. See the
[quick start](../README.md#quick-start) to install it on Windows, or
[the Linux packages](INSTALLATION.md#linux-packages). The
options, the output and the exit codes are the same on both; where something
differs on Linux, it is said there.

[Search syntax](#searching) · [Examples](#examples) · [Options](#option-reference)
· [Output and exit codes](#output-and-exit-codes) · [Index status](#checking-index-status)

## Searching

```text
compass [QUERY...] [OPTIONS]
compass search [QUERY...] [OPTIONS]
```

Running `compass` with no arguments prints the built-in help. `compass search`
is only needed when the query is one of the command words (`service`,
`status`, `index`, `search`): `compass search status` looks for files named
like "status" instead of showing the service status.

**Quote patterns and comparisons**, for example `'*.pdf'` and `'>10MiB'`
(double quotes in Command Prompt); otherwise the shell may interpret `*`, `>`,
`<` or `!` itself.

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

**Several words.** A query of two or more words separated by spaces, quoted
or not (`compass report q3` or `compass 'report q3'`), finds the names that
contain every word, in any order: `report q3` finds `Q3 report final.pdf` and
`report-q3.xlsx`. Each word matches on its own:

- as typed, anywhere in the name, extension included;
- or, from 3 characters on and unless typos are off (`--no-fuzzy`, or
  `--no-rank` without `--fuzzy`), within its own typo budget (1 edit up to
  five characters, 2 beyond, or `--max-edits`). A
  word with typos is compared with the beginnings of the name's words (after
  a character that is not a letter or digit, or at a camelCase hump), in the
  name without its extension unless the word contains a dot: `contrl panel`
  finds `Control Panel.lnk` and `myControlPanel.dll`, but not
  `mycontrolpanel.dll`.

`--no-multi-word` matches the query as one piece of text, spaces included, as
before. A wildcard pattern, `--exact` and a single word are not affected. A
query of several words can have at most 256 words; a longer one is refused
(exit 2) unless it is matched as one piece. The query and its filters together can have
at most 8 KiB of text, and a search that takes longer than 10 seconds is stopped; both
end with exit code 2.

Wildcard syntax:

| Pattern | Meaning | Example |
| --- | --- | --- |
| `*` | any characters within one name or path segment | `'*.log'` |
| `?` | exactly one character | `'IMG_????.jpg'` |
| `[abc]`, `[a-z]`, `[!0-9]` | one character from (or not from) a set | `'draft[0-9].docx'` |
| `{a,b}` | either alternative | `'*.{jpg,png}'` |
| `**` | any number of folders (only useful with `--path`) | `--path 'C:\Work\**\*.pdf'` |

Without `--case-sensitive` a pattern is read in lower case, sets included:
`[A-z]` is `[a-z]`, without the `_` that lies between `Z` and `a`.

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

With several words, match quality also comes first, best to worst:
- the words in the query's order as a phrase, with only spaces, punctuation
  or a camelCase hump between them (`q3 report` in `Annual Q3 report.pdf`,
  `control panel` in `ControlPanel.admx`);
- every word a whole word of the name;
- every word at the start of a word;
- a word inside a word;
- a word with typos.

Within a tier, the adjustments above apply, and also:

- a file whose name, or name without extension, is nothing but the phrase
  (`Control Panel.lnk`, `ControlPanel.admx`, `q3 report pdf` for
  `Q3 report.pdf`) gets the small bonus of a file whose full name is the
  query, worth about five folder levels, so a copy deep in the tree does not
  outrank everything else; folders get none;
- the more of the name the words cover, the higher it ranks, and words in
  the query's order and next to each other rank higher;
- each typo lowers a result, up to four typos.

These add up instead of ranking one after another, so a name with two typos
that the words cover well can rank above one with a single typo that they
cover poorly.

A ranked fuzzy search also matches names that merely contain the query,
because unranked fuzzy matching (`--no-rank --fuzzy`) of a query matched as
one piece compares whole names without extension, so `disc` would miss
`Discord` (three edits away). With several words, each word is compared with
the beginnings of the name's words, ranked or not. A name matches if it
contains the query or is within the edit limit. Ranked, a query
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
  home folder (`--under ~\Documents`, on Linux `~/Documents`); for a folder literally
  named `~`, write `.\~` (on Linux `./~`). A dot or a space at the end of a name is part of it, as on disk:
  `C:\Work.` is not `C:\Work`. On Windows, a folder with a name the system
  reserves, such as `nul`, cannot be given. On Linux the folder's name must be
  given in its exact case, whatever `--case-sensitive` says.
- `--path PATTERN` matches the **full path**. Without wildcards it is a
  substring test (`--path 'Projects\2026'`); with wildcards the pattern must
  match the whole path, and `*` does not cross a `\`, so use `**` for "any
  folders" (`--path 'C:\Work\**\draft*'`). `\` and `/` are interchangeable.
  On Linux only `/` separates folders (`--path '/home/ada/**/draft*'`); a `\`
  is part of a name, and in a pattern it is written `\\`.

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

On NTFS, the size and modified date of a file that a program keeps open while
writing to it (a log, a database, a virtual disk) can lag for as long as it
stays open. Compass reads them when Windows reports a change to the file,
which for an open file is usually its first change after it was opened and
then its close. Rebuilding the index can read the same out-of-date values.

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

The modified date of a file that a program keeps open while writing to it
can lag, as its size does (see **Size** above). On Linux some file systems keep
no creation date; it is then unknown.

**Attributes** — `--attr LIST` (alias `--attributes`), a comma-separated list
of Windows attributes, each with a meaning on Linux too. Prefix a name with `!` (or `-`) to require that the attribute is *not* set.
All listed conditions must hold.

| Name (aliases) | On Windows | On Linux |
| --- | --- | --- |
| `hidden` (`h`) | hidden attribute set, **or** the name starts with a dot | the name starts with a dot |
| `system` (`s`) | system file | never set |
| `readonly` (`read-only`, `ro`) | read-only | nobody has write permission |
| `archive` (`a`) | archive bit set | everything but folders and symbolic links |
| `reparse` (`reparse-point`, `symlink`) | symbolic link, junction or other reparse point | symbolic link |
| `directory` (`dir`) | is a folder | is a folder |

Example: `--attr '!hidden,!system'` hides hidden and system entries. On Linux a
symbolic link counts as a file even when it leads to a folder, and what is in
that folder is not listed below the link.

**Case** — `--case-sensitive` (alias `--case`) makes the query, `--path`, `--under` and
`--type` comparisons case-sensitive. Windows itself treats names
case-insensitively, so this is rarely needed there. Linux does not:
`Report.pdf` and `report.pdf` can be two files, and a search without this
option finds both.

**Unknown metadata never matches.** If Compass could not read a file's size or
dates (for example while the index is still being enriched), that file is
excluded by any size or date filter rather than treated as zero.

### Examples

Paths are those of Windows; on Linux write them with `/`.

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

## Option reference

The CLI turns its options into a `SearchRequest` (defined in `compass-core`),
which is sent to the service. The table lists every field the CLI sets; the
request has one more, `also` (paths to report beside the results, for the
launcher), which the CLI never sets, so `--json` never shows it.

| CLI option | `SearchRequest` field | Accepted values | Default |
| --- | --- | --- | --- |
| `QUERY...` (positional) | `query` | text, wildcard pattern, or fuzzy text; several words are joined with single spaces | none (match every name) |
| `--path PATTERN` | `path` | full-path substring or wildcard pattern | none |
| `--under DIR` (alias `--in`) | `under` | directory path, absolute or relative; a leading `~` is your home folder | none (all indexed roots) |
| `--exact` | `exact` | flag; cannot be used with `--fuzzy` | off |
| `--case-sensitive` (alias `--case`) | `case_sensitive` | flag | off (case-insensitive) |
| `--fuzzy`, `--no-fuzzy` | `fuzzy` | flags; tolerate typos, or not. An explicit `--fuzzy` requires a query without wildcards | on for ranked plain text; off for a wildcard, `--exact`, no query or `--no-rank` |
| `--max-edits N` | `max_edits` | `0`, `1`, `2`; requires fuzzy matching; with several words, per word | 1 for queries (or words) of ≤5 characters, else 2 |
| `--no-multi-word` | `multi_word` | flag; match the query as one piece of text instead of word by word (see [Several words](#how-the-query-matches-a-name)) | word by word |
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
the terminal, and what is not Unicode in a name is shown as `�`; use `--print0`
or `--json` when you need the raw path. Warnings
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
| `attributes` | Windows attribute bits: 1 read-only, 2 hidden, 4 system, 16 directory, 32 archive, 1024 reparse point. On Linux they are set from the meanings above |
| `complete` | `false` if the index might be missing files (still scanning, or an error is pending) |
| `warnings` | the messages of `conditions`, human-readable, for scripts written before conditions existed |
| `indexing` | `true` while the index is still changing on its own (a scan, loading the cache, catching up after a restart); an incomplete reply that is not indexing has a gap that asking again will not fill |
| `conditions` | what the service reports, each with a `severity` (`info`, `warning`, `error`), a stable `code` such as `scan.access_denied`, a `message`, the `path` when one path is the cause, and a `count` for a condition that stands for several. Scripts should branch on `severity` and `code`, never on the message |

Conditions are listed most severe first; the service bounds the list (at most
eight of one code and severity, then one that says how many more, and 32 in
all). An `info` condition is shown but never makes the index incomplete, and
neither does a problem saving the index to disk. The codes and what raises
them are in [ARCHITECTURE.md §5.1](ARCHITECTURE.md#51-conditions).

### Names that are not Unicode

Linux takes any bytes for a name, such as one in Latin-1 from an old archive, and Windows any
16-bit units. Each character that cannot be shown counts as a typo: `café` finds a `café.txt` in
Latin-1. A name with several of them is found by a part without any, or with `*`:
`'r*f*r*'` for `référé.txt`.

| Output | Such a character |
| --- | --- |
| one path per line, and messages | `�`. The path copied from here is not the file's. |
| `--print0` | the name itself. On Windows the output is UTF-8, with three bytes for an unpaired surrogate (WTF-8). On a terminal it is `�`. |
| `--json`, `compass status` | one character from U+10F000 to U+10F7FF, which stands for a byte on Linux (U+10F000 plus the byte) and for a unit on Windows (U+10F000 plus the unit less D800, in hexadecimal). A name that really has such a character shows it as the ones of its bytes or units. |

`--under` and `config.json` take a path as `--json` prints it. `--under` also takes the name
itself, as the shell completes it. To get the name from the JSON in Python:

```python
# Linux: the path as bytes, for open() and the functions of os
b"".join(bytes([ord(c) - 0x10F000]) if 0x10F080 <= ord(c) <= 0x10F0FF else c.encode() for c in path)
# Windows: the path as a str
"".join(chr(ord(c) - 0x10F000 + 0xD800) if 0x10F000 <= ord(c) <= 0x10F7FF else c for c in path)
```

### Exit codes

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
| `conditions` | open problems and notes, e.g. inaccessible folders or skipped names, each with a `severity`, a `code`, a `message`, and sometimes a `path` and a `count` (as in search results, see [ARCHITECTURE.md §5.1](ARCHITECTURE.md#51-conditions)) |
| `last_rescan_reason` | why the most recent recovery rescan happened, if any (informational) |
| `limited` | on Linux, `true` when only what your account can open is counted and told: you are neither root nor in [the group `compass`](INSTALLATION.md#linux-as-a-service) |
| `volumes` | the same, drive by drive: one object for each drive or share Compass indexes, or should but cannot read or find (below) |

Each object in `volumes` has these fields. A root that is a link (a
junction, a symbolic link, a mounted folder) is listed on its own, beside the
drive it is on:

| Field | Meaning |
| --- | --- |
| `path` | the drive (`C:\`), the share, or the folder that is a link; on Linux, where a disk is mounted, or the root as configured |
| `state` | `ready`; `indexing` while its content is being read or checked; `unreadable` when the service cannot open the drive; `unsupported` when that is the one Google Drive creates, which Compass does not index; `missing` when a drive named in `config.json` is not connected; `unknown` for a state newer than this version of the CLI |
| `complete` | whether the index covers everything on it |
| `files`, `folders` | how many of each the index holds, including those not searchable yet while it is `indexing` |
| `metadata_pending` | `true` while only its names are known, not yet the sizes and dates |
| `followed` | how changes are noticed: `journal` (the change journal), `watch` (watched while the service runs, and scanned at each start and every 15 minutes, except a whole disk that the Linux service follows, which is scanned at each start only), or `unknown` before its first scan |
| `denied` | how many files and folders the service was refused access to (a folder that failed for several reasons at once is not counted, only reported in `conditions`) |
| `last_caught_up_unix` | when the service last saw that it had read the change journal to its end, so `null` for a drive without one (Unix seconds) |
| `last_update_unix` | when something read from it last went into the index, `null` after a restart until something does (Unix seconds) |
| `last_scan_unix` | when it was last scanned in full (Unix seconds) |

`compass status` also reads the version of the latest release from GitHub
while it waits for the service, for at most 2 seconds, and when it is newer
than the CLI adds an `info` condition with the code `update.available`, whose
message names the version and its release page. It never changes `complete`
or the exit code, and a check that fails or takes longer says nothing. Set
`COMPASS_NO_UPDATE_CHECK` (to anything) to skip it. The CLI does not install
anything: the [launcher](LAUNCHER.md#updates) does, or on Linux you install
[the newer package](INSTALLATION.md#linux-packages) yourself.

The index updates itself as files change. The installed service scans a drive
once, when it is first started; after that it follows the drive's change
journal, and a restart picks up from where it stopped, including whatever
changed in between, without scanning again. A fixed NTFS drive that has no
change journal gets one, created by the service during that first scan (see
[`create_journals`](INSTALLATION.md#configuration-and-management)), and is
followed through it from then on. It scans a
drive again by itself when it has to: the roots or exclusions on that drive changed, its journal
was replaced or no longer reaches back far enough, or something on it could
not be read or placed (a check every 15 minutes, while that is so). Each
drive is scanned on its own: the others keep their results, and what changed
on them during the scan is read from their journals once it ends. Folders it
is denied access to are
not a reason, since a scan cannot read them until the permissions change:
the service remembers them across restarts, reads just those folders again
an hour after it first sees them, then daily, and until they can be read,
results are reported as incomplete. They are also incomplete while there is a
drive the service cannot open (`scan.drive_unreadable`), such as one locked by
BitLocker; it is read by itself once it opens. The drive Google Drive creates
cannot be indexed, since only your own account can open it, and does not make
results incomplete: `compass status` mentions it with an `info` condition
(`scan.drive_unsupported`). Another account of the computer, or a script that
runs as the system, cannot tell that it is Google's and has the warning. Drives and folders it can only watch (a
drive without a change journal, such as an exFAT one, or everything in
foreground mode) are rescanned at every start and every 15 minutes. If results ever look
wrong, an administrator can force a fresh scan with `compass index rebuild`.

On Linux there is no change journal: every start reads everything again, and
changes are followed while the host runs. The service follows disks with ext4,
XFS or btrfs whole; other disks, and everything in a host started in a terminal, are watched
folder by folder and read again every 15 minutes. A rebuild is for root or, on a host
started in a terminal, for the account that started it. `compass service` works on
Windows only (exit code 2); on Linux systemd manages
[the service](INSTALLATION.md#linux-as-a-service).

## Changes to search options

### Changed 2026-12-19

A query of several words matches word by word (see
[Several words](#how-the-query-matches-a-name)):

- Unquoted words are one query: `compass report q3` used to be a usage error
  (exit 2) and now searches for both words.
- A quoted query with spaces finds names containing every word, in any order,
  so it may find more names and exit with 0 where it used to exit with 1.
  `--no-multi-word` gives the old match.
- The request has a new field, `multi_word` (default `false`, the old match),
  which the CLI sets unless `--no-multi-word` is given. An older service
  ignores it and matches the whole text as before.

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
