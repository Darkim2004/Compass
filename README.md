# Compass

Compass is a Rust command-line file finder for Windows. A background service maintains a persistent SQLite index and an in-memory filename index. Local users can search indexed filenames and filesystem metadata; Windows still controls access when opening files.

## Build

Install stable Rust with the Windows MSVC toolchain and Visual Studio C++ Build Tools, then:

```powershell
cargo build --workspace --release
cargo test --workspace
```

Both executables are produced in `target\release`. The optional workspace-local GNU toolchain can be selected with `. .\scripts\dev-env.ps1` in a PowerShell session that permits local scripts.

## Install

Installed service mode has not yet been validated end to end (install, start,
NTFS journal replay, stop); foreground mode is validated by the smoke test. See
[ARCHITECTURE.md](ARCHITECTURE.md) for how Compass works, and
[AGENTS.md](AGENTS.md) for development priorities and environment
troubleshooting.

Run in an administrator terminal from the build directory, keeping both executables together:

```powershell
.\compass.exe service install
```

This copies the executables to `C:\Program Files\Compass`, registers an automatic LocalSystem service, configures recovery, and starts it. Add that directory to your user PATH to use `compass` from any terminal. Search and status work without elevation:

```powershell
compass report
compass '*.pdf' --under 'C:\Work'
compass report --ext pdf,docx --size '>10MiB'
compass --path 'C:\Work\**\draft*' --modified '>=2026-01-01'
compass repotr --fuzzy
compass report.pdf --exact
compass --type dir --under 'C:\Work'
compass status
```

Plain text matches a case-insensitive filename substring. Wildcards support `*`, `?`, character classes, alternatives, and recursive `**` path segments. Quote patterns and comparisons in PowerShell. `--path` matches the full path; `--under` restricts a directory subtree. Use `--case-sensitive` to override matching. `compass search status` searches for a filename containing the reserved command name `status`.

Fuzzy matching tolerates insertions, deletions, substitutions, and adjacent transpositions. It compares the filename stem unless the query contains a dot, defaults to one edit for queries up to five characters and two otherwise, and sorts by distance/name/path. Override with `--max-edits 0`, `1`, or `2`. Fuzzy filename queries cannot contain wildcards or use `--exact`.

Other filters include `--created`, `--modified`, `--type file|dir|any`, and `--attr hidden,readonly,system` (prefix an attribute with `!` to exclude it, for example `--attr '!hidden'`). Different filters combine with AND; extensions combine with OR. Sizes accept comparison operators and units such as B, KB, MB, KiB, and MiB. Dates accept ISO calendar dates (local midnight) or RFC 3339 timestamps. Directory sizes are unknown.

Output is one absolute path per line. `--json` includes metadata and completeness; `--print0` produces NUL-separated paths. `--limit N` limits results. Exit codes are 0 for matches, 1 for no matches, 2 for errors, and 3 when coverage is incomplete. Unknown metadata never satisfies a metadata filter.

## Configuration and management

The service stores its database and configuration under `%ProgramData%\Compass`, writable only by administrators and SYSTEM. Create `config.json` there to override fixed-drive discovery or exclude subtrees:

```json
{
  "roots": ["C:\\", "D:\\"],
  "exclusions": ["C:\\BuildCache"]
}
```

Restart the service after configuration changes. Management requires an administrator terminal:

```powershell
compass service stop
compass service start
compass index rebuild
compass service uninstall
```

Uninstall preserves the stored index. The service exposes search/status through a local-only named pipe and checks administrative rights for rebuild requests. Restricted filenames may appear in results; no file contents are exposed through IPC. The CLI refuses to talk to a pipe that is not owned by SYSTEM or Administrators, so another program cannot pose as the service.

The service logs to `%ProgramData%\Compass\logs\service.log` (readable by administrators; about 1 MB, with one older copy kept as `service.log.1`). Files whose names are not valid Unicode are skipped and mentioned in `compass status` warnings, but do not make results incomplete.

## Development

Foreground mode uses the current directory as its default root and `.compass-dev` as its data directory. It does not register a service:

```powershell
$env:COMPASS_ROOTS = 'C:\TestFiles'
$env:COMPASS_DATA_DIR = "$PWD\.compass-dev"
$env:COMPASS_PIPE_NAME = '\\.\pipe\Compass.Development'
.\target\debug\compass-service.exe --foreground
```

Run the CLI with the same `COMPASS_PIPE_NAME` in another terminal. Foreground-only overrides also include semicolon-separated `COMPASS_EXCLUSIONS`. Keep the data directory outside indexed roots or let the built-in exclusion prune it.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\smoke-test.ps1
cargo test -p compass-core --release benchmark_one_million_entries -- --ignored --nocapture
```

The smoke test runs an isolated foreground host and verifies searches, fuzzy matching, combined filters, creation, directory rename, and deletion. Its fixture/logs remain under `.tools` for inspection.

The workspace separates portable search/storage (`compass-core`), filesystem adapters (`compass-windows`), service/IPC (`compass-service`), and CLI (`compass-cli`). Inside the service, the crate root and the IPC protocol are portable, and the Windows host lives under `src/windows/` with one module per responsibility. [ARCHITECTURE.md](ARCHITECTURE.md) explains each piece. Linux service support and embedding-based content search are future work. Core tests run on Windows and Linux in CI.

## Validation and current limits

The Windows workspace passes all 54 automated tests, formatting, and Clippy with warnings denied. On Linux (checked in WSL), the service crate also passes Clippy and its portable tests. The optimized release build succeeds. The release foreground smoke test passes search, fuzzy matching, filters, creation, directory rename, deletion, and restart reconciliation. Earlier Application Control blocks have been resolved. The installed SCM service lifecycle has not been tested on this machine.

Run the live NTFS backend check from an administrator terminal on an NTFS drive:

```powershell
cargo test -p compass-windows live_ntfs -- --ignored --nocapture
```

This test creates and removes its own temporary fixture. The current tool session could query journal settings but could not open the raw volume handle, so live NTFS enumeration/replay remains unverified here.

The primary database currently identifies entries by normalized path. NTFS file-ID mappings are reconstructed at startup; saved journal cursors are diagnostic checkpoints rather than a complete persisted file-ID graph. The service periodically reconciles with a scan as well as consuming changes. Fixed drives with drive letters are discovered automatically. Native filenames that cannot be represented as Unicode are skipped with coverage warnings. These are v0.1 limitations to address before treating the index as a complete catalogue of every possible Windows filename. See [BENCHMARKS.md](BENCHMARKS.md) for measured query latency and memory-estimate limits.
