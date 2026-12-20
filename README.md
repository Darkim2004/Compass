<p align="center">
  <img src="crates/compass-ui/icons-source.svg" alt="Compass logo" width="120" height="120">
</p>

<h1 align="center">Compass</h1>

<p align="center">
  <strong>Instant file search for Windows</strong>, from the terminal or a hotkey launcher.
</p>

<p align="center">
  <a href="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml"><img src="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011-0078D4" alt="Platform: Windows 11">
  <img src="https://img.shields.io/badge/built%20with-Rust-B7410E" alt="Built with Rust">
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#searching">Searching</a> ·
  <a href="#launcher-preview">Launcher</a> ·
  <a href="#documentation">Documentation</a>
</p>

Compass indexes file and folder names in the background so you can search
as files change. Results are ranked by default, and plain-text searches
tolerate typos. You can narrow a search by folder, file type, size or date.

Any local user can search indexed names and metadata, including for files
they cannot open. Windows still controls who can open each file. Compass
does not read file contents.

## Quick start

Compass runs on **Windows 11 x64**. [Build the installer from source](docs/INSTALLATION.md#building-from-source).
Published installers will appear on [GitHub Releases](https://github.com/Darkim2004/Compass/releases).

1. Run the setup program as an administrator. The installer is unsigned, so
   Windows SmartScreen may ask for confirmation.
2. Open a new PowerShell window and run `compass report`, or open Compass
   from the Start menu and press **Alt+Space** to search with the launcher.

The service begins indexing fixed drives with drive letters during setup.
You can search during the first scan. Run `compass status` to check its progress.

## Searching

```powershell
compass report                        # Best matches for "report"
compass repotr                        # Finds names like "report.docx"
compass '*.pdf' --under 'C:\Work'     # PDFs anywhere below C:\Work
compass invoice --modified 7d         # Invoices modified in the last seven days
```

The CLI searches files by default. Add `--kind any` to include folders.
Use `--json` for structured output or `--print0` for NUL-separated paths.
See the [CLI reference](docs/CLI.md) for all options and exit codes.
The size and date of a file that a program keeps open while writing to it,
such as a log, can lag until it is closed (see the size filter in the
[CLI reference](docs/CLI.md#filters)).

## Launcher

Press **Alt+Space** and type to find files, folders and applications. Press
**Enter** to open the selected result or **Ctrl+Enter** to show it in Explorer.
These are the defaults; the keys of the window's actions can be changed in
Settings. The bar also answers calculations and unit conversions (`2*21`,
`10 km in mi`; [details](docs/LAUNCHER.md#calculations-and-conversions)).

The launcher remembers what you open from it and the filter values you use,
on this computer only (`%LOCALAPPDATA%\Compass`), to rank and suggest them.
Clear history forgets them, and the history setting turns this off
([details](docs/LAUNCHER.md#settings)).

[![Compass demo showing launcher search, filters, and PowerShell](docs/assets/compass-demo.webp)](docs/assets/compass-demo.mp4)

See the [launcher guide](docs/LAUNCHER.md) for search filters, keyboard
shortcuts, settings and updates.

## Documentation

- [Installation and service management](docs/INSTALLATION.md) covers
  building from source, choosing what gets indexed, upgrades and uninstalling.
- [CLI reference](docs/CLI.md) covers search syntax, ranking, options, output
  and exit codes.
- [Launcher guide](docs/LAUNCHER.md) covers filters, keyboard shortcuts,
  settings and updates.
- [Validation and limitations](docs/VALIDATION.md) and
  [benchmarks](docs/BENCHMARKS.md) describe what has been tested and measured.
- [Development](DEVELOPMENT.md), [architecture](docs/ARCHITECTURE.md) and
  [contributing](CONTRIBUTING.md) cover working on Compass. Planned work is
  tracked in [GitHub Issues](https://github.com/Darkim2004/Compass/issues).

## Acknowledgements

Fuzzy filename search (`--fuzzy`) measures the optimal string alignment
(restricted Damerau-Levenshtein) distance with the bit-parallel algorithm of
Heikki Hyyrö, from
[Bit-parallel approximate string matching algorithms with transposition](https://researchportal.tuni.fi/en/publications/bit-parallel-approximate-string-matching-algorithms-with-transpos/).
Many thanks to the author for such elegant work.

Ranked searches walk first the names that could rank highest, an idea from the tiered indexes of Knut Magne Risvik, Yngve Aasheim
and Mathias Lidal,
[Multi-tier architecture for Web search engines](https://doi.org/10.1109/laweb.2003.1250291)
(LA-WEB 2003), and stop once nothing unseen can enter the top results, the
stopping rule of the threshold algorithm of Ronald Fagin, Amnon Lotem and
Moni Naor,
[Optimal aggregation algorithms for middleware](https://arxiv.org/abs/cs/0204046)
(JCSS 2003).
