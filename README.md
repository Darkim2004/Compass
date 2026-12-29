<p align="center">
  <img src="crates/compass-ui/icons-source.svg" alt="Compass logo" width="120" height="120">
</p>

<h1 align="center">Compass</h1>

<p align="center">
  <strong>Fast, open-source file search and app launcher for Windows 11 and Linux</strong>, from a hotkey or the terminal.
</p>

<p align="center">
  <a href="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml"><img src="https://github.com/Darkim2004/Compass/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011%20%7C%20Linux-0078D4" alt="Platform: Windows 11 and Linux">
  <img src="https://img.shields.io/badge/built%20with-Rust-B7410E" alt="Built with Rust">
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="https://github.com/Darkim2004/Compass/releases/latest"><strong>Download</strong></a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#launcher">Launcher</a> ·
  <a href="#command-line">Command line</a> ·
  <a href="#privacy-and-permissions">Privacy</a> ·
  <a href="#documentation">Documentation</a>
</p>

[![Compass demo showing launcher search, filters, and PowerShell](docs/assets/compass-demo.webp)](docs/assets/compass-demo.mp4)

Press **Alt+Space** (on Linux **Super+Alt+Space**), type a few letters and open
the file, folder or app you were looking for. Compass keeps its own index of file and folder names and
updates it as files change, so it needs neither Windows Search nor another
search tool.

- **Forgiving search:** `notpead` finds Notepad, and `report q3` finds
  `Q3 Sales Report.xlsx`. The best matches come first, and what you open
  often moves up.
- **Filters:** narrow a search by type, folder, size or date, as in
  `report :type pdf :modified 7d`.
- **Quick answers:** `2*21`, `10 km in mi` and `100 usd in eur` are answered
  in the bar. Currencies use the European Central Bank's daily rates.
- **Command line:** the same index from the terminal, with JSON output for
  scripts.

## Quick start

On **Windows 11** (x64):

1. Download `Compass_<version>_x64-setup.exe` from the
   [latest release](https://github.com/Darkim2004/Compass/releases/latest)
   and run it. It asks for administrator rights. It is not signed yet, so
   Windows SmartScreen may warn you first: choose **More info**, then
   **Run anyway**.
2. Leave **Run Compass** ticked at the end, then press **Alt+Space** and type.

Compass starts indexing your fixed drives during setup, and you can search
during the first scan. To remove it, use Settings > Apps > Installed apps.
You can also [build the installer from source](docs/INSTALLATION.md#building-from-source).

On **Linux** (x86-64), tested on **Ubuntu with GNOME** and **Fedora with KDE Plasma**:

1. Download the `.deb` or the `.rpm` from the
   [latest release](https://github.com/Darkim2004/Compass/releases/latest) and
   install it from the folder it is in:

   ```bash
   sudo apt update && sudo apt install ./compass_*_amd64.deb   # Ubuntu, Debian, Mint
   sudo dnf install ./compass-*.x86_64.rpm                     # Fedora
   ```

2. Start **Compass** from the applications menu, then press **Super+Alt+Space**
   (Super is the Windows key) and type. KDE Plasma 6 first asks whether Compass may
   have this shortcut.

Compass starts indexing the computer's own disks as soon as it is installed. The
installation guide has [other distributions and what they need](docs/INSTALLATION.md#linux-packages),
and the launcher guide [what differs from Windows](docs/LAUNCHER.md#on-linux).

## Launcher

Press **Enter** to open the selected result, **Ctrl+Enter** to show it in its
folder or **Ctrl+Shift+C** to copy its path. These keys can be changed in
Settings, and so can the hotkey, except where the desktop keeps it, as KDE Plasma
does ([the hotkey on Linux](docs/LAUNCHER.md#on-linux)).

See the [launcher guide](docs/LAUNCHER.md) for filters, calculations and
conversions, keyboard shortcuts, settings and updates.

## Command line

Open a new terminal after installing:

```powershell
compass report                        # Best matches for "report"
compass repotr                        # Finds names like "report.docx"
compass '*.pdf' --under 'C:\Work'     # PDFs anywhere below C:\Work
compass invoice --modified 7d         # Invoices modified in the last seven days
```

The CLI searches files by default. Add `--kind any` to include folders.
Use `--json` for structured output or `--print0` for NUL-separated paths.
Run `compass status` to check the index, and see the
[CLI reference](docs/CLI.md) for all options and exit codes.

## Privacy and permissions

- **Why administrator rights?** Setup installs a Windows service that reads
  the drives' file tables and change journals to build the index and keep it
  current. On Linux the package installs a service that reads the disks, under an
  account of its own and not as root. The launcher itself runs without
  administrator rights.
- **What is indexed?** Names, sizes, dates and attributes, never file
  contents. [You choose](docs/INSTALLATION.md#configuration-and-management)
  which drives and folders.
- **Who can search?** On Windows, any local user can search all indexed names
  and metadata, including for files they cannot open. On Linux any account can
  search, and finds only what is in folders it can open; root and the members of the
  group `compass` find every name. The system still controls who can open each file.
- **What goes online?** The service never uses the network. The launcher
  checks GitHub for updates and downloads the exchange rates; both can be
  turned off in Settings. `compass status` also checks for a new version.
- **What is remembered?** What you open from the launcher and the filter
  values you use, on this computer only, to rank and suggest them. You can
  clear this history or [turn it off](docs/LAUNCHER.md#settings).

## Current limits

- It runs on Windows 11 (x64) and Linux, where the packages and the launcher are for x86-64
  only.
- On Linux it was tested on Ubuntu with GNOME and on Fedora with KDE Plasma. The packages also
  install on [other distributions](docs/INSTALLATION.md#linux-packages), and on other desktops
  you may have to [add the shortcut yourself](docs/LAUNCHER.md#on-linux).
- It searches names, not the text inside files, and has no plugins.
- Only fixed drives are indexed by default, not network shares or removable
  drives ([details](docs/INSTALLATION.md#configuration-and-management)).
- The size and date of a file that a program keeps open while writing to it,
  such as a log, can lag until it is closed
  ([details](docs/CLI.md#filters)).

## Documentation

- [Installation and service management](docs/INSTALLATION.md) covers
  building from source, choosing what gets indexed, upgrades, uninstalling and
  Linux.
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
