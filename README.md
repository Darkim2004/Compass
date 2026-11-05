# Compass

Compass is a fast command-line file finder for Windows. A background service
keeps an index of the file and folder names on your drives (plus their size,
dates and attributes), so a search answers immediately instead of walking the
disk every time.

```powershell
compass report                      # files whose name contains "report"
compass '*.pdf' --under 'C:\Work'   # PDF files anywhere below C:\Work
compass repotr --fuzzy              # tolerate typos: finds "report.docx"
```

Any local user can search the index, including names of files they cannot
open; opening a file is still governed by normal Windows permissions. Compass
never reads or exposes file contents.

- [Quick start](#quick-start)
- [Searching](#searching)
- [Option reference](#option-reference)
- [Output and exit codes](#output-and-exit-codes)
- [Checking index status](#checking-index-status)
- [Configuration and management](#configuration-and-management)
- [Building from source](#building-from-source)
- [Development](#development)
- [Validation and current limits](#validation-and-current-limits)

## Quick start

1. [Build](#building-from-source) Compass, or obtain `compass.exe` and
   `compass-service.exe` (keep both files in the same folder).
2. Open an **administrator** terminal in that folder and run:

   ```powershell
   .\compass.exe service install
   ```

   This copies both programs to `C:\Program Files\Compass`, registers the
   `CompassIndexService` Windows service (automatic start, restarts on
   failure) and starts it. By default every fixed drive with a drive letter is
   indexed.
3. Add `C:\Program Files\Compass` to your user `PATH` so `compass` works from
   any terminal. Searching does not need administrator rights.
4. Run `compass status` to see indexing progress. While the first scan is
   running you already get results, but they are flagged as incomplete
   (exit code 3).

> Installed service mode has not yet been validated end to end on real
> hardware (install, start, NTFS journal replay, stop). Foreground mode, used
> for development, is validated by the smoke test. See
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
| Substring (default) | `compass report` | `Report.pdf`, `old_report_v2.txt` | Case-insensitive by default. |
| Exact name | `compass report.pdf --exact` | only `report.pdf` / `REPORT.PDF` | The whole name must be equal. |
| Wildcard | `compass 'rep*.pdf'` | `report.pdf`, `rep1.pdf` | Used automatically when the query contains `*`, `?`, `[` or `{`. The pattern must match the **whole** name. |
| Fuzzy | `compass repotr --fuzzy` | `report.pdf`, `reprot.txt` | Tolerates typos. Results are ranked best match first. |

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
- Results are sorted by number of edits, then by name, then by path.
- Fuzzy queries cannot contain wildcards and cannot be combined with `--exact`.

### Filters

Filters narrow the results further. Every filter you give must be satisfied
(they combine with AND); the only exception is the list of extensions in
`--ext`, where any one of them is enough (OR). You can omit the query and use
only filters, e.g. `compass --ext iso --size '>1GiB'`.

**Location**

- `--under DIR` keeps only entries inside `DIR` (at any depth). A relative
  path is resolved against the current directory, so `compass notes --under .`
  searches the current folder.
- `--path PATTERN` matches the **full path**. Without wildcards it is a
  substring test (`--path 'Projects\2026'`); with wildcards the pattern must
  match the whole path, and `*` does not cross a `\`, so use `**` for "any
  folders" (`--path 'C:\Work\**\draft*'`). `\` and `/` are interchangeable.

**Type** — `--type file` (default), `--type dir`, or `--type any`.
Folders are **not** returned unless you ask for `dir` or `any`.

**Extensions** — `--ext pdf,docx` (comma-separated, leading dot optional,
case-insensitive by default). Files without an extension never match.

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

Each date option can be given only once, so a range such as "during
January" cannot be written as two `--modified` bounds; for a single day use
`--modified 2026-01-15`, otherwise use one bound and filter the `--json`
timestamps yourself.

**Attributes** — `--attr LIST`, a comma-separated list of Windows attributes.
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

**Case** — `--case-sensitive` makes the query, `--path`, `--under` and
`--ext` comparisons case-sensitive. Windows itself treats names
case-insensitively, so this is rarely needed.

**Unknown metadata never matches.** If Compass could not read a file's size or
dates (for example while the index is still being enriched), that file is
excluded by any size or date filter rather than treated as zero.

### Examples

```powershell
compass budget                                     # names containing "budget"
compass budget --type any                          # ...including folders
compass report.pdf --exact                         # exactly this name
compass '*.{jpg,png}' --under 'D:\Photos'          # images under D:\Photos
compass --ext mp4,mkv --size '>1GiB'               # large videos anywhere
compass --path 'C:\Work\**\draft*' --modified '>=2026-01-01'
compass invoice --created '>=2026-10-01' --ext pdf
compass --type dir --under 'C:\Work' --limit 20    # first 20 folders in C:\Work
compass --attr hidden --under $HOME                # hidden files in your profile
compass setings --fuzzy --max-edits 1              # finds "settings.json"
compass '*.log' --json                             # paths plus size, dates, attributes
```

## Option reference

The CLI turns its options into a `SearchRequest` (defined in `compass-core`),
which is sent to the service. The table lists every field.

| CLI option | `SearchRequest` field | Accepted values | Default |
| --- | --- | --- | --- |
| `QUERY` (positional) | `query` | text, wildcard pattern, or fuzzy text | none (match every name) |
| `--path PATTERN` | `path` | full-path substring or wildcard pattern | none |
| `--under DIR` | `under` | directory path, absolute or relative | none (all indexed roots) |
| `--exact` | `exact` | flag; cannot be used with `--fuzzy` | off |
| `--case-sensitive` | `case_sensitive` | flag | off (case-insensitive) |
| `--fuzzy` | `fuzzy` | flag; requires a query without wildcards | off |
| `--max-edits N` | `max_edits` | `0`, `1`, `2`; requires `--fuzzy` | 1 for queries of ≤5 characters, else 2 |
| `--ext LIST` | `extensions` | comma-separated, e.g. `pdf,docx` | none (any extension) |
| `--size EXPR` | `size` | e.g. `'>10MiB'`, `'<=500KB'` | none |
| `--created EXPR` | `created` | e.g. `'>=2026-01-01'`, RFC 3339 timestamp | none |
| `--modified EXPR` | `modified` | as `--created` | none |
| `--type KIND` | `kind` | `file`, `dir`, `any` | `file` |
| `--attr LIST` | `attributes` | `hidden`, `system`, `readonly`, `archive`, `reparse`, `directory`, each optionally prefixed with `!` | none |
| `--limit N` | `limit` | maximum number of results | unlimited |

Output options (not part of `SearchRequest`):

| CLI option | Effect |
| --- | --- |
| `--json` | print the full response as JSON (see below) |
| `--print0` | separate paths with NUL characters instead of newlines; cannot be combined with `--json` |
| `--help`, `--version` | show help or version |

Requests are validated before they are sent, so a mistake such as
`--size '>10XB'` or `--max-edits 1` without `--fuzzy` is reported immediately
with exit code 2.

## Output and exit codes

By default Compass prints one absolute path per line. Non-fuzzy results are
listed in index order, not alphabetically; fuzzy results are ranked. Control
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
  "warnings": []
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
| `warnings` | human-readable reasons when `complete` is `false`, plus notices |

Exit codes, useful in scripts:

| Code | Meaning |
| --- | --- |
| 0 | at least one match, index complete |
| 1 | no matches, index complete |
| 2 | error (invalid option, service not running, ...) |
| 3 | the index is incomplete; the results printed may be missing some files. This takes precedence over 0 and 1. |

## Checking index status

`compass status` prints a JSON summary of the service:

| Field | Meaning |
| --- | --- |
| `indexed_entries` | number of files and folders in the index |
| `complete` | whether the index currently covers everything (same meaning as in search results) |
| `last_scan_unix` | when the last full scan finished (Unix seconds) |
| `scan_in_progress` | `true` while a full scan is running |
| `warnings` | open problems, e.g. inaccessible folders or skipped names |
| `last_rescan_reason` | why the most recent recovery rescan happened, if any (informational) |

The index updates itself as files change, and reconciles with a full scan every
15 minutes. If results ever look wrong, an administrator can force a fresh scan
with `compass index rebuild`.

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
  with a drive letter is indexed (network shares and volumes mounted without a
  letter are not).
- `exclusions`: subtrees that are never indexed.

Restart the service after editing the file. Management commands need an
administrator terminal:

| Command | Effect |
| --- | --- |
| `compass service install` | install, configure and start the service |
| `compass service start` / `stop` | start or stop the service |
| `compass service uninstall` | remove the service (the stored index is kept) |
| `compass index rebuild` | discard the current index and rescan everything |
| `compass status` | show index status (no elevation needed) |

Security notes: the service listens only on a local named pipe; it serves
searches, status and (for administrators) rebuilds, and nothing else. Names of
files in restricted folders may appear in results, but no file contents are
exposed. The CLI refuses to talk to a pipe not owned by SYSTEM or
Administrators, so another program cannot pose as the service.

The service logs to `%ProgramData%\Compass\logs\service.log` (readable by
administrators; about 1 MB, with one older copy kept as `service.log.1`). Files
whose names are not valid Unicode are skipped and mentioned in
`compass status` warnings, but do not make results incomplete.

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

See [ARCHITECTURE.md](ARCHITECTURE.md) for how Compass works, and
[AGENTS.md](AGENTS.md) for development priorities and environment
troubleshooting.

## Development

Foreground mode runs the indexer in your terminal without registering a
service. It uses the current directory as its default root and `.compass-dev`
as its data directory:

```powershell
$env:COMPASS_ROOTS = 'C:\TestFiles'
$env:COMPASS_DATA_DIR = "$PWD\.compass-dev"
$env:COMPASS_PIPE_NAME = '\\.\pipe\Compass.Development'
.\target\debug\compass-service.exe --foreground
```

Run the CLI with the same `COMPASS_PIPE_NAME` in another terminal.
Foreground-only overrides also include semicolon-separated
`COMPASS_EXCLUSIONS` (and `COMPASS_ROOTS` also accepts several
semicolon-separated roots). Keep the data directory outside indexed roots or
let the built-in exclusion prune it.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\smoke-test.ps1
cargo test -p compass-core --release benchmark_one_million_entries -- --ignored --nocapture
```

The smoke test runs an isolated foreground host and verifies searches, fuzzy
matching, combined filters, creation, directory rename, and deletion. Its
fixture/logs remain under `.tools` for inspection.

The workspace separates portable search/storage (`compass-core`), filesystem
adapters (`compass-windows`), service/IPC (`compass-service`), and CLI
(`compass-cli`). Inside the service, the crate root and the IPC protocol are
portable, and the Windows host lives under `src/windows/` with one module per
responsibility. [ARCHITECTURE.md](ARCHITECTURE.md) explains each piece. Linux
service support and embedding-based content search are future work. Core tests
run on Windows and Linux in CI.

## Validation and current limits

The Windows workspace passes all 54 automated tests, formatting, and Clippy
with warnings denied. On Linux (checked in WSL), the service crate also passes
Clippy and its portable tests. The optimized release build succeeds. The
release foreground smoke test passes search, fuzzy matching, filters, creation,
directory rename, deletion, and restart reconciliation. Earlier Application
Control blocks have been resolved. The installed SCM service lifecycle has not
been tested on this machine.

Run the live NTFS backend check from an administrator terminal on an NTFS
drive:

```powershell
cargo test -p compass-windows live_ntfs -- --ignored --nocapture
```

This test creates and removes its own temporary fixture. The current tool
session could query journal settings but could not open the raw volume handle,
so live NTFS enumeration/replay remains unverified here.

The primary database currently identifies entries by normalized path. NTFS
file-ID mappings are reconstructed at startup; saved journal cursors are
diagnostic checkpoints rather than a complete persisted file-ID graph. The
service periodically reconciles with a scan as well as consuming changes.
Fixed drives with drive letters are discovered automatically. Native filenames
that cannot be represented as Unicode are skipped with coverage warnings. These
are v0.1 limitations to address before treating the index as a complete
catalogue of every possible Windows filename. See
[BENCHMARKS.md](BENCHMARKS.md) for measured query latency and memory-estimate
limits.
