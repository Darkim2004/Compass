# Validation and current limits

CI runs formatting, Clippy (warnings denied), the whole test suite and an
end-to-end smoke test on Windows, the same for every crate but the launcher on
Ubuntu, and the launcher page's checks. A few tests are run by hand, because they need an
administrator, a real volume, a long benchmark, this machine's Start menu or
the clipboard (see [DEVELOPMENT.md](../DEVELOPMENT.md#5-tests)).
The foreground smoke test covers search, fuzzy matching, filters, creation,
directory rename, deletion and restart reconciliation. On Linux a second test
installs the service under systemd and checks who may search, disks that are
mounted and unmounted, a crash and the stop.

The installed service was validated by hand on a disposable Windows 11 VM,
first with one small folder and then with the whole C: drive (about 400,000
files; see [BENCHMARKS.md](BENCHMARKS.md) for the measurements). The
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
entry does at sign-in and after a reinstall.

Files with several names (hard links, which Windows uses for most files in
`C:\Windows\System32`) are found under every name and kept up to date as
names are added, renamed or removed, and a change made through one name
updates the size and date shown under all of them. One limitation concerns
sizes: a file that a program keeps open while writing to it (a log, a
database, a virtual disk) can show an older size and modified date until it
is closed, and rebuilding the index does not reliably refresh them while it
stays open ([BENCHMARKS.md](BENCHMARKS.md#files-held-open-while-written-2026-12-10)). The index stores each
folder name once and rebuilds paths only for results, and it also serves as
the namespace the change journal is followed in, so no name is kept twice. It
needs about 136 bytes per entry, the namespace included
([BENCHMARKS.md](BENCHMARKS.md#posting-lists-found-by-position-2026-12-23)); at 180
bytes per entry, on a drive with 510,000 files, the service used about
110 MiB of memory in all (see
[BENCHMARKS.md](BENCHMARKS.md#one-index-for-searching-and-for-the-journal-differential-saves-2026-11-11)).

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
[BENCHMARKS.md](BENCHMARKS.md) for measured query latency and memory-estimate
limits.
