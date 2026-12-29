# Compass architecture

This document is the overview of Compass's design: how the crates fit
together, how one search flows through them, how the service starts,
scans, follows changes and stops, when results are trustworthy, the
threads and locks, the security model and the known limits. Each crate,
and each subsystem of the service, is described in a file of its own under
[`architecture/`](architecture/) (see [[compass-core](architecture/compass-core.md)](#3-crates-and-subsystems)).
Together they are the authoritative description of the design and its
invariants; keep them in step with the code, which carries almost no
comments. [DEVELOPMENT.md](../DEVELOPMENT.md) covers setup, the build and
test loop, and change checklists; [CODING_STANDARDS.md](CODING_STANDARDS.md)
the coding conventions; planned work and known bugs are GitHub issues.

## Contents

1. [The big picture](#1-the-big-picture)
2. [Following one search end to end](#2-following-one-search-end-to-end)
3. [Crates and subsystems](#3-crates-and-subsystems)
4. [Lifecycles: startup, full scans, live updates, shutdown](#4-lifecycles)
5. [Completeness: when results are trustworthy](#5-completeness-when-results-are-trustworthy)
   ([5.1 Conditions](#51-conditions))
6. [Threads and locking](#6-threads-and-locking)
7. [Security model](#7-security-model)
8. [Testing](#8-testing)
9. [Known limits and direction](#9-known-limits-and-direction)

---

## 1. The big picture

Compass is a file finder in two halves. A long-running **host** process keeps
an index of every file and directory name (plus size, timestamps and
attributes) in memory, and keeps it current as the filesystem changes. A short
**CLI** process sends one query to the host over a local named pipe (a Unix
socket on Linux) and prints the results. Searching never walks the disk: it only consults the in-memory
index, which is why a query over millions of files takes microseconds to
milliseconds.

The Cargo workspace has five crates and produces two executables:

```mermaid
graph TD
    cli["compass-cli<br/><i>compass.exe</i>"]
    service["compass-service<br/><i>compass-service.exe + library</i>"]
    windows["compass-windows<br/>filesystem adapters"]
    log["compass-log<br/>rotating log file"]
    core["compass-core<br/>records, search, conditions, SQLite store"]

    cli -->|"Request / Reply types,<br/>request(), manage_service()"| service
    cli -->|"SearchRequest, local validation"| core
    service --> windows
    service --> log
    service --> core
    windows -->|"Entry, Condition"| core
    log -->|"Severity, Condition"| core
```

| Crate | Depends on | Role |
| --- | --- | --- |
| `compass-core` | nothing Compass-specific | The data model (`Entry`, `SearchRequest`, `Response`), the conditions every component reports with (`Condition`, `Severity`, the codes of [§5.1](#51-conditions)), the in-memory `SearchIndex`, query parsing and matching, and the SQLite `Store`. No OS APIs, so it builds and tests on any platform. |
| `compass-log` | core | The size-capped, rotating log file that the service and the launcher write, one line per message, with the severity and, for a condition, its code ([the service's crate root](architecture/compass-service/README.md#crate-root-and-portable-modules)). Portable. |
| `compass-windows` | core | Turns the filesystem into `Entry` records: a portable recursive walker, fixed-drive discovery, and the raw NTFS APIs (MFT enumeration, USN journal reads, open-by-file-ID). Windows-only code is behind `cfg(windows)`. |
| `compass-service` | core, log, windows | The host: Windows service (SCM) integration, the foreground development host, the indexing worker, change tracking, persistence, the named-pipe (on Linux, Unix socket) server and client, and installation. Also a library, so the CLI can reuse its IPC client. |
| `compass-cli` | core, service | The `compass` command: argument parsing, local query validation, sending requests, formatting output, exit codes. |

A sixth crate, `compass-ui`, is the graphical launcher ([the launcher](architecture/compass-ui.md)). It is a client of
the host like the CLI, with its own executable and a web page in `ui/`; the rest
of this document is about the five crates above.

The host runs in one of two modes:

- **Installed service**: registered with the Windows Service Control Manager
  (SCM), running as LocalSystem, indexing the roots in `config.json` (every
  fixed drive by default). Because it is
  privileged it can read the NTFS Master File Table and USN change journal
  directly, which is much faster than walking directories. On Linux it runs
  under systemd with an account of its own, indexes every disk of the computer by default, and walks and
  watches them ([disks and mounts](architecture/compass-service/mounts.md)).
- **Foreground**: started by hand with `compass-service --foreground` for
  development. It runs as the current user, indexes the current directory (on
  Linux the home folder; or `COMPASS_ROOTS`), and uses a directory walk plus filesystem notifications
  instead of the privileged NTFS path.

---

## 2. Following one search end to end

Running `compass report --type pdf` touches nearly every layer. This is the
path on Windows; on Linux a Unix socket takes the pipe's place, and the client
checks the account of the process that listens ([IPC](architecture/compass-service/ipc.md)):

```mermaid
sequenceDiagram
    participant CLI as compass.exe
    participant Client as service::windows::client
    participant Server as service::windows::server
    participant State as State (RwLock)
    participant Index as core::SearchIndex

    CLI->>CLI: parse args into SearchRequest
    CLI->>Index: search() on an EMPTY index (validation only)
    CLI->>Client: request(Request::Search)
    Client->>Client: open pipe (identification-level), wait if busy
    Client->>Client: verify pipe owner is SYSTEM/Administrators
    Client->>Server: [len][JSON request]
    Server->>State: read lock
    State->>Index: find(request)
    Index-->>State: matching entries, and the also ones
    State-->>Server: Response {entries, also, complete, indexing, conditions}
    Server-->>Client: SearchStart, SearchChunk..., SearchEnd frames
    Client-->>CLI: Reply::Search(Response)
    CLI->>CLI: print paths, warning messages to stderr, exit 0/1/3
```

1. **The CLI builds a `SearchRequest`** from its arguments (`--under` is made
   absolute here, because only the client knows its current directory, and
   the values of `compass_core::input` are resolved, [filters](architecture/compass-core.md#filters)).
2. **It validates locally** by running the query against an empty
   `SearchIndex`. Every parse error (a bad size like `>10XB`, a fuzzy query with
   wildcards) surfaces immediately without contacting the service.
3. **`compass_service::request`** opens the pipe, checks that it really belongs
   to the service, and writes the request as one length-prefixed JSON frame.
4. **The server thread** for that connection takes a *read* lock on the shared
   `State` and calls `State::query`, which runs `SearchIndex::find` and
   attaches the index's current completeness and conditions ([§5.1](#51-conditions)).
   `find` is the search plus the paths the request names in `also` (the
   launcher's remembered items; the CLI never sets it), which it reports
   beside the ranked entries when the index holds them and the request admits
   them, checked with the search's own filters ([compass-core](architecture/compass-core.md#search)).
5. **The reply is streamed as frames**, so a huge result set never needs to fit
   in one 4 MiB message. Each entry is serialized once, straight into the frame
   being filled. The `also` entries follow the ranked ones in chunks of their
   own, which an older client reads as empty.
6. **The CLI prints** one path per line (or JSON, or NUL-separated), writes
   warnings to stderr, and exits with `0` (matches), `1` (no matches), `2`
   (error) or `3` (the index is incomplete, so results may be missing).

---

## 3. Crates and subsystems

| Document | Covers |
| --- | --- |
| [compass-core](architecture/compass-core.md) | records, the data model, path identity, the search index, matching, ranking, filters and typed input, the SQLite store |
| [compass-windows](architecture/compass-windows.md) | the directory walker and the NTFS backend (MFT enumeration, USN journal) |
| [compass-service](architecture/compass-service/README.md) | the service's crate root, portable modules and source tree |
| [host lifecycle](architecture/compass-service/host.md) | process start to exit, configuration, installation, `PATH`, the launcher's startup entry, the setup program |
| [IPC](architecture/compass-service/ipc.md) | the client and server halves both transports share, the Windows pipe and its security descriptors, the Linux socket and who may connect to it |
| [index state](architecture/compass-service/state.md) | `State`, deltas, scopes and persistence |
| [indexing](architecture/compass-service/indexing.md) | units, the scanner worker, scans, journal creation, volume trees, journal replay, metadata |
| [drives and watched roots](architecture/compass-service/drives.md) | drive polls, parked volumes, watched roots and safe removal |
| [following a whole disk on Linux](architecture/compass-service/fanotify.md) | how fanotify follows a file system, why it needs no walk, its limits |
| [encrypted folders on Linux](architecture/compass-service/encryption.md) | how locking and unlocking a folder is noticed, its limits |
| [watching a tree on Linux](architecture/compass-service/inotify.md) | how inotify watches a tree without a gap, its limits |
| [disks and mounts on Linux](architecture/compass-service/mounts.md) | the disks indexed by default, what is mounted below a root, mounts that come and go |
| [compass-cli](architecture/compass-cli.md) | the `compass` command |
| [compass-ui](architecture/compass-ui.md) | the launcher's Rust side: modules, page bridge, shell icons, known limits |
| [compass-ui on Linux](architecture/compass-ui-linux.md) | what is different there: the hotkey, the window, opening, one launcher per session |
| [ui](architecture/ui.md) | the launcher's page and its search flow |

---

## 4. Lifecycles

### 4.1 Startup

```mermaid
sequenceDiagram
    participant Host as host()
    participant Store as SQLite store
    participant Scanner as scanner thread
    participant Pipe as pipe thread

    Host->>Host: data dir, protect ACL (service), log::init
    Host->>Host: State::loading() (no results yet)
    Host->>Host: configured_settings + exclude data dir
    Host->>Host: Listener::open (claim the pipe or socket)
    Host->>Scanner: start_scanner (watch non-journaled roots, on Linux at the first scan)
    Host->>Pipe: spawn Listener::serve
    Host->>Host: report Running to SCM, wait for stop
    Scanner->>Store: open + load_index_while (cached index)
    Scanner->>Host: State::publish_cached
    Scanner->>Store: saved state: notes, checkpoints, names
    alt some volumes resumable, their journals continuing
        Scanner->>Host: State::resume (those volumes)
        Scanner->>Scanner: scan the other volumes, keeping these
        Scanner->>Scanner: replay their journals from the saved positions
    else
        Scanner->>Scanner: full scan
    end
```

The pipe answers from the first moment. While the cached index is being read
(a second or two for half a million entries, several on a cold disk) a search
returns nothing, with `complete = false`, `indexing` and the info condition
`index.loading` ("loading the cached index"), instead of failing to connect
(only what the start resumes is loaded, below); and since the SCM is told `Running`
without waiting for the load (which runs on the scanner thread), a large index
on a slow disk cannot run into its 30-second start timeout. After the load,
searches run against the cached index and keep reporting `complete = false` until it has been brought up to date, so the CLI
exits with `3` instead of pretending the results are current. A stop request
during the load ends it within a few thousand rows.

**Resuming instead of scanning.** The store holds, for every journaled
volume, every name of every file (what the `VolumeTree` follows in the
index) and the journal position as of the last committed batch ([the store](architecture/compass-core.md#store-the-sqlite-cache)). The
saved names are added to the index the cached records were just loaded into
(`resume_unit` is given the live index cell, and `VolumeTree::restore`
calls `add_names`): the names find the nodes of the records' paths, and only
files without a record, those outside the indexed scope, need nodes of their
own. Reading the journal from that position replays everything that
changed since, whether the host was running or not, exactly as live replay
does, so a start need not enumerate the MFT or list a single directory.

**Only what a start can resume from is stored** (issue #106). A start resumes
only a unit with a saved journal position, and parks only such a unit, so
the store keeps entries and denied paths only of units it holds a journal
position for (with something outstanding or not), and of the units it keeps
as stored until a probe tells what became of them (`Persistence::keep`). A
unit followed by a watcher alone (exFAT and FAT drives, NTFS volumes without
a journal, every unit of the foreground host) is left out: only its note is
saved, so its scans and changes write nothing else to `index.db`, and a store
written before this loses its rows at the first whole save that leaves the
unit out. A root that is a link is such a unit too, inside the one of the
drive that holds it ([indexing](architecture/compass-service/indexing.md), issue #211).

**Only what is resumed is served** (user decision, 2026-11-28, issue #39).
What the cache holds of a unit that is scanned at this start may be stale
whatever its volume, since no journal says what changed while no host ran,
so it is neither published nor read: searches miss that unit until its scan
is published (a full scan publishes each volume's names as soon as they
are enumerated, [§4.2](#42-full-scans); a scan of some units, after the resumed ones are
kept). Before anything is loaded, `plan_start` decides which units the
start resumes. For each saved unit on a drive letter it compares what is
on the letter now (`Attached::found`, from the start's probe; a letter the
polls do not follow is read then, and none is known when the drives could
not be listed) with the saved fingerprint (`standing`, [indexing](architecture/compass-service/drives.md) `drives.rs`; a
note saved before fingerprints were kept is compared by its journal and
root ID):

- its volume (`Here`): kept, and resumed when everything below holds;
  otherwise it is scanned and its rows stay in the store until the scan
  replaces them;
- another volume (`Replaced`, a reformat on the same letter included):
  parked when a start could resume it, otherwise forgotten. Either way
  nothing of it is published, even when parking or forgetting fails;
- nothing (`Gone`): parked when a start could resume it (issue #94); what is
  left is forgotten by `load_into` when the unit is not indexed now;
- unknown (the letter is unclear, its GUID cannot be read, or the drives
  could not be listed): a probe that fails says nothing, so nothing is
  forgotten or moved on it. A unit a start could resume is parked, off the
  index and out of reach of a rewrite of `index.db`; when it cannot be
  parked it stays in `index.db`, unserved and kept through every save
  (`Persistence::keep`). One that cannot be parked and is not indexed now
  (a drive found automatically, when the drives could not be listed) is
  not forgotten by `load_into` either, and stays kept, however long it
  takes, until a poll that lists the drives tells what is on its letter
  (`DriveMonitor::tells`: a volume read in full there, or none), which
  parks it if it can be then and forgets it otherwise
  (`Scanner::undecided`, `settle_undecided`). If it is indexed now
  it is *unverified* (`Scanner::unverified`), indexing, its watcher paths
  and follow-up scans dropped: neither scanned nor served
  until a poll positively finds a volume on its letter, whether or not the
  letter changed, which resumes it from where it was parked when it is its
  volume (`settle_unverified`) and scans it otherwise, or until
  `UNVERIFIED_PATIENCE` (60 s) has passed, after which it is scanned. That
  scan is published even when no poll read the volume's GUID, as for a
  volume that has none (a SUBST drive): the one exception to publishing
  only what a letter positively holds (user decision, 2026-11-29), so that
  a letter whose GUID cannot be read for good is still indexed. A unit
  that could not be resumed anyway is scanned.

Then what was parked of a volume that is here now goes back into the store
when it can be resumed (`parked_refusal`, [indexing](architecture/compass-service/drives.md) `parked.rs`), found by its
fingerprint on whatever letter it was parked from, so a volume that moved
to another letter, or two that swapped letters, resume on their new ones.
A file read back stays until its unit is resumed (`StartPlan::unparked`),
so a resume that fails leaves it to try again. The parked volumes past
their age or the budget are deleted before and after. `load_into` then
loads only the rows under the resumed units' roots
(`Store::load_index_under_while`; an entry of a volume mounted in a folder
of another is that volume's, `unit_of`), reads each resumed unit's
identity again (`still_its_volume`), drops one whose letter does not hold
it any more (`StartPlan::changed`), which then waits, indexing and not
scanned, for a probe that positively finds its volume (`Scanner::hold_changed`,
`held`), what the store holds of it kept meanwhile and parked if it turns
out to be gone, whatever the live state says is due (`unloaded`), so a
volume that moved to another letter resumes there, and publishes the rest
**staged** (user decision, 2026-11-29):
their roots are hidden (`SearchIndex::hide`, which `search` and `find` skip while
every other operation sees the records, so the ranking stays exact), and
each is served only once its own journal has caught up, whatever another
journal did, and its letter is checked again to hold the volume saved
(`Scanner::reveal_staged`, which reveals it and deletes the parked file it
was read back from); the replay is reported until nothing is staged. A
unit that fails the check has its staged entries and journal dropped
unserved, keeps its parked file (and what the store holds of it is kept,
as for a batch that could not be confirmed), and waits, indexing,
for a probe that positively finds its volume, which has it scanned, or
confirms it gone. A scan that keeps a staged unit keeps it
hidden (`seed::keep`). A saved unit
that is not indexed now is forgotten in the store after the publish (issue
#97), so no rebuild is needed to drop it, unless it shares paths with a
unit indexed now (a volume mounted in a folder of one, a share under
another; `leaves_whole`), which the rebuild drops. When the store has no
unit notes nothing is resumed, so nothing is published. The planning and
the clean-up check the stop flag between units.

Each unit (each volume, [indexing](architecture/compass-service/indexing.md)) is resumed on its own (`Scanner::resume`,
`resume_unit`, issue #93), when all of this holds for it; anything else
means that unit is scanned. `plan_start` checks all but the names before
the publish (`start_resumable`); a unit whose resume then fails has its
published subtree taken out of the index again before it is scanned, with
any unit resumed under it. When its letter does not hold its volume any
more by then (`still_its_volume`), it is not scanned but held and kept, as
for a change `load_into` found: that is a drive that cannot be confirmed
again, not a journal that cannot carry on on a volume known to be there.
The conditions are:

- its saved note says it may be resumed: its last scan covered everything
  it could, it is followed through a journal, and nothing has been left
  outstanding on it since (`State::due`, [index state](architecture/compass-service/state.md)). Paths the service was denied
  do not count: they are saved with the index as recovery state ([the store](architecture/compass-core.md#store-the-sqlite-cache)) and
  are not a gap a scan could close;
- its scope note equals the current one: the same roots on the volume, the
  same exclusions that matter to them (compared by identity), the same
  backend, the same format number (`RESUME_FORMAT`, to be raised whenever a
  change to indexing makes an older saved index unfit to continue from);
- its journal still continues from the saved position
  (`UsnJournal::continues`): the same journal ID, and a position neither
  older than the journal's first record nor beyond its next one. A journal
  that was deleted and recreated, or has discarded records since, fails this,
  and so does another volume now on the drive letter (it has a journal of
  its own);
- the volume on its letter is the one saved: the same fingerprint (its
  volume GUID and serial, issue #39), or, for a note saved before
  fingerprints were kept, the same root file ID, which a resume then
  completes with the fingerprint read;
- its saved names can be read;
- the cached index loaded without error (a failed load leaves the store marked
  dirty, which rules out resuming any unit, [§4.4](#44-persistence-failures)).

A unit that is not resumed is logged with why (`not resuming E:\ from the
saved index: ...; it is scanned, and nothing saved of it is served
meanwhile`), and so is a saved unit that is not indexed any more (`... is
not indexed any more; its saved entries are left out`). The units that
cannot be resumed (a volume without a journal always) are then scanned,
keeping the resumed ones as they are ([§4.2](#42-full-scans)), before the resumed journals
are replayed; with none resumed, it is a full scan. A fixed NTFS volume
without a journal gets one at that scan when it may ([indexing](architecture/compass-service/indexing.md)), so the next
start resumes it. Such a unit not indexed
any more takes a rebuild that scans nothing, which leaves its entries out.

The foreground host never resumes: it has no journals, so it scans at every
start.

A resumed unit counts as scanned as of the previous run's last full scan,
and the index stays incomplete, with a `replay` issue, until the journals
have been read to their end and the units that were not resumed have been
scanned. `State::resume` also restores the resumed units' saved unreadable
paths as the path conditions they were (logging `restored N unreadable paths
from the saved index`), so an index saved with denied paths resumes exactly
as incomplete as it was, without a scan, and the scanner retries those paths
([§4.3](#43-live-updates)). On a volume with half a million entries a restart is complete
again in about 1.4 s (1.1 s loading the index, 0.23 s placing the volume's
saved names in it), against about 10 s for the scan.
`compass index rebuild` still forces a scan.

### 4.2 Full scans

**Foreground (portable path).** One cancellable walk of all roots ([the directory walker](architecture/compass-windows.md#the-directory-walker)).
Entries keep walk order, so results list in a stable order.

**Service (NTFS path), per volume** (roots are grouped so each volume is
enumerated once):

1. **Bookmark the journal first.** `query_usn_cursor` runs *before*
   enumeration, so any change that happens during the scan is replayed
   afterwards and none is lost.
2. **Enumerate the MFT** and note every name it reports in an index
   (`index_snapshot`): each as a file known by ID, and for each in-scope path
   a name-only record.
3. **Publish names early.** `publish_partial_volume` builds a new index from
   these names plus everything already known on other volumes. It is built
   outside the lock and only swapped in under it. Files on a large drive become
   findable by name in seconds, while the scan is still marked in progress.
4. **Index from the metadata walk** (`seed_volume`). The scoped walk of the
   volume's roots goes straight into a new index, the seed's, which the
   volume's `VolumeTree` is in from the start; it is authoritative for what
   it reaches, including second hard-link names the MFT omits. The walk lists
   directories in batches and reports each entry's file ID ([the directory walker](architecture/compass-windows.md#the-directory-walker)), and each
   entry is inserted with its ID (`VolumeTree::index_walked`), so the walk
   builds the volume's namespace as it builds the records. A file found under
   a name the index did not have for it has several names (a hard link): the
   index now knows them all, so later journal records for the file refresh
   every one of them. The names the walk did not reach (outside the roots,
   excluded, in directories it cannot list), which the early index knows, are
   then taken over from it (`adopt_names`), so that journal records about them
   can still be placed; a file the walk found under one name and the
   enumeration under another has several. The enumeration reports only a
   file's first name, so a file whose other names the walk did not reach
   either would still look like it had one. Its other names come from the
   volume's file layout (`enumerate_linked_names`, every name of each file
   with several), read on a thread of its own while the walk runs and taken
   over after it (`adopt_links`, issue #37). Not while the enumeration runs:
   the two passes over the MFT then take twice as long each, and names became
   searchable 0.7 s later. If the layout cannot be read, a warning is logged
   and the scan goes on without it.
5. **Read files with several names individually** (`refresh_linked_files`).
   A directory lists its own copy of a file's size and timestamps, which NTFS
   refreshes only under the name the file was changed or last opened
   through, so the listing can be stale under *any* of the file's names. Each such file that has an indexed name has its own
   record read once by ID, applied to all its indexed names: about 37,000
   reads on a Windows installation, a second in all. Files with no indexed
   name are not read.
6. **Names the walk did not reach.** The names in the partial publish that
   the walk did not list (in directories it cannot read, say) are stat-ed
   individually; files that vanished are dropped; files whose metadata is
   still unknown keep their MFT record and make the scan incomplete.
   The early index is not kept: once the new one is published, every name is
   held once.
7. Keep the `VolumeJournal` for live replay.

The log records how long each step took (`MFT records enumerated`, `entries
listed`, `index written to the store`).

If a volume has no journal, the service first tries to create one
(`journal_creation.rs`, [indexing](architecture/compass-service/indexing.md)): on success the cursor is taken from it and the
volume is seeded from its MFT like any journaled one, with a
`scan.journal_created` condition (info). If no journal is usable or created,
or enumeration fails, Compass falls back to
the portable walk for those roots, uses notifications for them, and adds a
`scan.journal_unavailable` condition (info: the results are right).

**After either path:** the store is brought to the new index ([the store](architecture/compass-core.md#store-the-sqlite-cache): only the
rows that differ are written, so a scan that finds almost what was there
writes almost nothing) and then
the new index replaces the old one, the scan's conditions and completeness are
recorded, and every per-path and category condition (journal ones, including
`journal.read_failed`) is cleared, since the fresh
scan reconciles them. The watch conditions are re-evaluated by the following
`WatchSet::sync_after` ([indexing](architecture/compass-service/indexing.md): only a walk made while one watch stayed whole
and quiet clears one; a walked root whose watch reported trouble gets
`watch.events_lost` as the scan is published), and the store's by
`Persistence::report` ([§4.4](#44-persistence-failures)). A full scan
is cancelled (publishing nothing) if a stop arrives.

**A scan of some units** (issue #93: the units a start could not resume, one
whose journal could not be read, those due at the periodic check) is the
same for the units it scans, into an index that starts from the others as
they are (`seed::keep`, [indexing](architecture/compass-service/indexing.md)): their records and file names are copied from
the live index, and their journals go on from the positions they had. Only
the scanned units' conditions are settled, and `last_full_scan_unix` is left
as it was. The names are not published early: the index is served as it was
until the scan is done. On the test VM copying 1.14 million entries of four
volumes took about 2.5 s and the save 1.7 s (`docs/BENCHMARKS.md`).

When every root is a plain drive-letter path, none of the others' is inside a
scanned one, and the store holds the others as their journals do, the others are not copied
(issues #103 and #143): the scan goes into an empty index, only its own
volumes are saved, and what differs from the live index (for a drive that
arrives, everything; for a rescan that finds nothing changed, nothing) is
applied to it in place, under the locks. That takes at most 200,000 records
and names (`APPEND_LIMIT`), the old names counted as one per file; past it a
copy of the others is built outside the locks. A unit whose drive cannot be
confirmed is removed whole under the locks, however large, as a departure
removes it. Everything that takes long or can be stopped (the copy, working
out what differs) is done before the drive is confirmed and the store
written; publication then follows at once. The cost of connecting or
rescanning a small drive is then about its own scan, plus, for a volume the
index already holds, a pass over the live index outside the write lock.

### 4.3 Live updates

| Source | Covers | Granularity |
| --- | --- | --- |
| USN journal | Roots on journaled NTFS volumes (service mode), except those that are links or inside one | Exact per-record changes, every 2 s |
| A mark on the whole disk ([fanotify](architecture/compass-service/fanotify.md)) | On Linux, in the service: roots on ext4, XFS and btrfs | Changed paths, re-walked as subtrees |
| Watches (`notify` on Windows, [inotify](architecture/compass-service/inotify.md) on Linux) | Every other root (all roots in foreground mode) | Changed paths, re-walked as subtrees |
| Periodic full scan | Every 15 min, **only when one is due** | Full reconciliation |
| Retry of denied paths | Paths the service may not read, checked every 15 min when no full scan is due | Each path, an hour after it is first seen, then daily |
| Drive probes | The eligible drive letters, every 5 s ([indexing](architecture/compass-service/indexing.md)) | A drive that leaves is dropped, one that arrives is scanned |
| Encryption keys | On Linux, the encrypted folders known, every 5 s and after each batch of changes ([encrypted folders](architecture/compass-service/encryption.md)) | A folder unlocked is read, one locked loses its rows |
| Removal guards | Watched roots on a volume of their own letter ([indexing](architecture/compass-service/indexing.md), issue #104) | A volume about to be removed has its watches released and is not read; a probe follows at once |

The periodic scan is the only thing that notices a change on a root that is only
watched when a notification is lost, and the only thing that settles
outstanding conditions. The scanner checks every 15 minutes, and scans the
units that are due (`Scanner::due`), keeping the others as they are ([§4.2](#42-full-scans)):

- a unit followed neither through a journal nor by marks on its disks (every unit
  in foreground mode); and
- the units of `State::due()`: the unit's last scan did not complete its
  coverage, a path on it could not be read for a reason other than denied
  access, a journal record on it could not be placed, or one of its roots
  cannot be watched (a scan can settle these). A gap that belongs to no unit
  makes them all due.

Paths denied to the service are not a reason. A scan cannot read them until
someone changes the permissions, and each scan reads the whole volume and
holds back live updates. They are recovery state, saved with the index ([the store](architecture/compass-core.md#store-the-sqlite-cache))
and restored when it is resumed ([§4.1](#41-startup)), and the scanner reads just them again
(`Scanner::retry_unreadable`, with `UnreadableRetry` keeping each path's
schedule). It runs at the same 15-minute check, on every unit the scan then
due does not read again: each unreadable path whose retry is due is
rescanned (`rescan_into`, without
removing what is under it first, since nothing there was read and what the
journal placed meanwhile is current) and the result is committed as an
incremental delta, unit by unit, and only when the unit's letter positively
holds its volume before and after the read and the unit waits for no drive
probe (issue #94): the delta carries no journal position, so a path read as
removed while its drive went away would be a deletion no journal recorded,
which resuming the parked volume would never undo. Otherwise it stays due.
The first retry of a path is an hour after the scanner
first sees it, later ones daily while it stays denied; a path no longer
unreadable is forgotten. A path that can be read now is indexed, and its
condition leaves the live index and the store; one that cannot stays as it
is. The log says `reading again N paths that could not be read`. This is the
user's decision for issues #20 and #49. A permission change on a journaled
volume is usually seen sooner: its journal record has the denied directory
walked again at once ([indexing](architecture/compass-service/indexing.md)), so the retry is for what no record reports.

Rebuild requests and watcher rescans are unaffected by the retry. When a
unit is followed through its journal and nothing but denied paths is
outstanding on it, a scan would find nothing new, at the price of reading the
whole volume again and holding back live updates meanwhile, so none runs: a
healthy installed service scans each volume once, when it is first indexed,
and from then on only follows its journal, across restarts too ([§4.1](#41-startup)),
whatever another volume needs. An index whose only gaps are denied paths
counts as healthy in this sense, though it answers `complete = false` ([§5](#5-completeness-when-results-are-trustworthy)).

Both incremental sources produce a `Delta`, committed through `commit_delta`
(store first, then index). A watch that lost changes or ended, as the
backend reports it, makes its root unsettled (`watch.events_lost`) and
escalates to a scan of its unit ([indexing](architecture/compass-service/indexing.md), issue #99), and a journal read
failure to a scan of its volume; the latter shows as the
`journal.read_failed` error until that scan finishes.

**A directory that moves** is the one change a journal record makes to more
than the record's own path. Replay moves the directory's node in the index at
once, which carries every record below it along; those records now sit at the
destination with whatever metadata they had. The delta lists the directory in
`moved`, removes its old path and rescans the destination. When the delta is
applied, the records under moved directories are dropped first and the
rescan's upserts index the directory afresh from the disk, so no stale record
outlives the rescan (searches in between may see the old records at the new
path, or none). A directory moved out of the indexed scope has its records
dropped immediately, because nothing is rescanned. The store, which goes by
path, deletes the old path's range and upserts the rescanned entries; it never
sees the intermediate state.

**A directory's own times** change when a name in it is added, removed or
renamed. Replay reads such a directory again after the buffer holding the
record ([indexing](architecture/compass-service/indexing.md), issue #110). On a watched root it is read again when the
watcher reports its own path or a path above it, which nothing guarantees
for a change to one of its entries: there it may keep its old times until
the unit's next scan, which the 15-minute check runs because a watched unit
is always due. That is not a deadline: the scan has to run and finish
first.

### 4.4 Persistence failures

The store is a cache, so none of its failures stops the host; they differ in
what happens to the file:

- **The database file itself is unusable**: SQLite reports it as corrupt or
  as not a database, a row holds a value of the wrong type, or its schema
  version is newer than this build knows (after a downgrade). The file is
  renamed to `index.db.bad`, replacing any earlier one, its write-ahead log
  is removed, and a new database is created and filled by the scan. The
  `store.corrupt` warning says so (it is also logged). This holds whether the
  fault shows when opening, when loading or on a later write. Before this,
  such a file made the host fail at every start, and the SCM's recovery
  actions restarted it in a loop. `store.corrupt` clears once the replacement
  holds the whole index, that is, after a successful full save; if the
  database was set aside and rebuilt within one save, no state ever showed it,
  and the log line is its only record.
- **Anything else** (a locked file, an access check, a full disk): the file
  is left alone. At start the host serves an empty index, raises
  `store.write_failed` and tries again later.

If writing the store fails, the live index is updated anyway and the store is
marked failing: `store.write_failed` is raised as a warning at the first
failed write. The scanner then brings the store up to date with the live
index (`Persistence::replace_all`, reopening it if needed; only rows that
differ are written, and if the database file was replaced, that is all of
them) on a back-off: the first retry after 15 s, then after twice as long
each time, up to 5 minutes between attempts.
When a save succeeds, the condition clears. If writes keep failing for 10
minutes with changes unsaved, it becomes an error, because the index is not
being saved.

Neither store condition makes the index incomplete ([§5](#5-completeness-when-results-are-trustworthy)): the index in memory
is right, it is only not being saved, and a client that treated this as
"results may be missing" would be wrong. The cost shows elsewhere: a restart
before a save succeeds starts from an older cache.

### 4.5 Shutdown

When a stop arrives (SCM Stop/Shutdown or Ctrl+C; on Linux also SIGTERM and SIGHUP):

1. The host reports `StopPending` (checkpoint 1, 30 s wait hint) and sets the
   shared stop flag. Walks, MFT enumeration and journal draining all check it
   and return promptly.
2. The listener is woken so it notices the flag (`Listener::wake`): on Windows
   a throwaway client connects to the pipe, ending `ConnectNamedPipe`; on Linux
   the listening socket is shut down, which ends `accept` even when the
   socket's file is gone.
3. The pipe thread is joined (checkpoint 2), then the scanner thread.
   Per-client threads hold nothing the shutdown waits for.
4. The SCM is told `Stopped`, with a failure exit code if the listener had
   failed.

---

## 5. Completeness: when results are trustworthy

`complete` is derived from the conditions ([§5.1](#51-conditions)). `State::complete()` is

> not indexing, **and** the last scan of every unit (every volume, [indexing](architecture/compass-service/indexing.md))
> finished with full coverage, **and** no condition of severity warning or
> above is outstanding, except the store's (codes that start with `store.`).

Where "outstanding" covers the last scan's conditions, the category
conditions (`issues`) and the per-path ones (`path_issues`). In terms of the
sources:

- a full scan is not running, no unit is still to be scanned for the first time (one whose
  drive is reported as `scan.drive_unreadable` does not count,
  [the state](architecture/compass-service/state.md)), the cached index is not loading
  (`cache`) and a resumed index is not catching up with the journal (`replay`): that is
  *indexing*;
- the last scan of each unit was complete (`State::scans`; a resumed unit
  counts as scanned);
- there is no unresolved path condition (for example "metadata unavailable
  for …") and no category condition of severity warning or above: a root
  that cannot be watched (`watch:`), changed entries that could not be placed
  (`journal:`), a journal that could not be read (`journal-read:`).

Two kinds of condition never count. **Info** (a policy, or progress that
`indexing` already reports): a volume followed without its journal, the
metadata still being read. **The store's**
(`store.write_failed`, `store.corrupt`): the index in memory is right, only its
copy on disk is not (user decision, issue #20; [§4.4](#44-persistence-failures)).

**Completeness is not resume safety.** `complete` says whether searches may
miss something; `State::due()` says which units a scan could settle
something on, which is also what decides whether a unit's saved state may be
resumed ([index state](architecture/compass-service/state.md)). A path denied to the service makes `complete` false but asks
for no scan and does not stop a resume: it is saved as recovery state,
restored when its unit is resumed, and retried on its own ([§4.3](#43-live-updates)). Every other
gap asks for a scan of its unit and stops that unit's resume.

How conditions clear:

- **Per-path conditions** clear when that path is read again or removed: a
  rescan of it or of a folder above it, or, for a file, its metadata read
  again. A directory's own metadata clears nothing, since its conditions are
  about what is in it (issue #51). A denied path clears when a retry ([§4.3](#43-live-updates))
  or a journal record about it ([indexing](architecture/compass-service/indexing.md)) has it read in full, or when it is
  removed; the saved copy goes with the live condition, and the log says so.
- **Category conditions** clear when their cause succeeds: the watch is
  established, every record that could not be placed has been placed or its
  file deleted, a store write succeeds (`store.corrupt`: once the replacement
  database holds the whole index), the replay catches up, the cache is loaded.
- **A scan** reconciles everything on the units it scans except the watch
  and store conditions, which are re-evaluated by their owners
  (`WatchSet::sync`, `Persistence::report`); a full scan, everything but
  those. It also clears `journal.read_failed` for the volume it scans, since
  the scan is the recovery. What it could not read is what is left: its
  denied paths become the path conditions afresh.

Replies also say whether the index is **indexing** (`State::indexing`): a
full scan is running, a unit was never scanned or waits for a drive probe because its drive
changed while it was read ([§4.3](#43-live-updates)), unless that drive is reported as
`scan.drive_unreadable`, or the `cache` or `replay` condition is present. That is
the part of incompleteness that settles on its own; what remains incomplete
once nothing is indexing is a lasting gap, which a client need not keep
asking about (the launcher backs off, [the search flow](architecture/ui.md#the-search-flow)).

Files that vanish before they can be read are silent removals, not
conditions.

### 5.1 Conditions

A **condition** is what the service, the CLI or the launcher says when
something is wrong or worth knowing: a severity, a stable code, a message for
people, and optionally the path it is about and a count (an aggregate of
many occurrences). The type is `compass_core::Condition`; the service sends
the list in `Response::conditions` and `Status::conditions` and in the
`SearchStart` frame, the log writes the same code on its line, and the CLI's
`--json` prints it. Severity is defined by what the reader can do, not by who
noticed it:

| Severity | Meaning in Compass |
| --- | --- |
| `info` | Normal operation or a policy; nothing is lacking that the user could expect to find. A scan, the cache load or the replay running. |
| `warning` | The component works and its results are right as far as they go, but coverage or freshness has a gap that does not close by itself soon: an unreadable folder, a root that cannot be watched, a store write that failed. |
| `error` | One request or action failed, or a promise is broken; the component carries on and the user can act (change the input, retry, ask an administrator): an invalid query, a failed action, a journal that cannot be read, a store that keeps failing. |
| `fatal` | The component cannot do its job at all, and nothing it can do alone changes that: the launcher cannot reach the service, or the service cannot start. |

The rules:

- **The service never sends `fatal`.** If a condition is fatal for the
  service, it has stopped: it logs `FATAL` with the code and exits with a
  service-specific code ([host lifecycle](architecture/compass-service/host.md)). A client derives fatal from the transport (no
  pipe or socket, no reply in time, a refused connection).
- **No client parses message text.** Messages are for people. A client decides
  from `severity`, `code`, `complete` and `indexing`. A reply from a service
  that predates conditions has only `warnings`; `Response::conditions()` turns
  each into a `legacy` warning.
- **A code is never reused** for another meaning, and a new one is an
  addition. Every code is in the table below (a test checks it). A severity
  that a peer does not know reads as a warning, so the frame is not refused.
- **Info travels but does not affect completeness.** The client decides
  whether to show it.
- **A failed request is never rewritten to a lower severity because a
  fallback exists.** A condition changes severity on its own only where it is
  retried (`store.write_failed`, from warning to error).
- **A condition that settles by itself in seconds is info** even though
  `complete` is false: the client reads `indexing`, not the severity.

The service bounds the list in a reply ([index state](architecture/compass-service/state.md)): most severe first, at most 8
per code and severity with one stand-in for the rest, at most 32 in all.

Every code, with the severity it is raised at and what raises it. A client of
the service sees only the codes the service sends; the others are the
launcher's own, in the same shape, and `host.*` appear only in the log.

| Code | Severity | Raised by / meaning |
| --- | --- | --- |
| `scan.access_denied` | warning | A folder or file could not be read because access was denied (a full scan's walk, a rescan, journal replay, or an NTFS name whose metadata could not be read, as the folder holding it or the file itself). Makes the index incomplete, but asks for no full scan and does not stop a resume: it is saved as recovery state, restored on resume, and retried path by path, an hour after it is first seen and then daily ([§4.3](#43-live-updates)). Info when the NTFS metadata walk cannot list a folder that holds no such file: the names in it are read one by one. |
| `scan.failed` | warning | The same for any other read failure; also a scan that failed as a whole, and a rescan that failed. Info when the NTFS metadata walk as a whole or one of its folders cannot be read. |
| `scan.non_unicode` | info | Retired (issue #223): sent by services up to 1.3. Never reused. |
| `scan.no_roots` | warning | No root is configured or available to scan. |
| `scan.drive_missing` | warning | A root listed in `config.json` whose drive is not connected (at start, or since it was removed): it is not indexed until the drive is back, one condition per root, with its path. Keeps the index incomplete but asks for no scan, so a missing drive costs no periodic rescans (issue #94). A drive found automatically (no roots listed) leaves silently instead. |
| `scan.drive_unreadable` | warning | A drive that is there but that the service cannot open (access denied, as for a volume mounted by one account's program, or locked by BitLocker), from the second poll in a row that finds it so until a poll confirms its volume or its departure is confirmed (one missed poll is not enough; issue #228), with the drive as its path. What is on it may be missing or out of date. Keeps the index incomplete but asks for no scan, and the index does not count as indexing for that drive; once the drive opens, it is scanned or resumed. Shown instead of `scan.drive_missing` for the same drive. A client that recognises a drive found automatically as Google Drive's takes this warning away (`scan.drive_unsupported`). |
| `scan.drive_unsupported` | info | Made by the client, never sent: a drive found automatically that the service cannot open and that the client recognised as Google Drive's, which only its own account can open, so it is outside what Compass indexes (user decision 2026-12-22, issue #228). It takes the place of the drive's `scan.drive_unreadable` and `watch.unavailable` in `compass status`, with the drive as its path, and the drive no longer counts in `complete` ([known drives](architecture/compass-service/drives.md)). A search leaves the drive out without a word. |
| `scan.journal_unavailable` | info | A volume or root is scanned and followed without its change journal (USN unavailable, or the NTFS seed failed and the walk was used); the watcher and periodic scans keep it fresh. |
| `scan.journal_created` | info | The service created a change journal on a fixed NTFS volume that had none (issue #95), with the volume as its path and the sizes NTFS gave in its message (whether the volume is then followed through it is said by the absence or presence of `scan.journal_unavailable`). Logged when the journal is created. Shown until the volume's next scan. |
| `index.loading` | info | The cached index is being read; results are not available yet. |
| `index.replaying` | info | A resumed index is catching up with the changes made since Compass last ran. |
| `index.metadata_pending` | info | The names are searchable; their metadata is still being read by the running full scan (a scan of some volumes publishes nothing early). |
| `watch.unavailable` | warning | A root that needs watching cannot be watched, so changes there are noticed only by the periodic scan. On Linux also a root with more folders than Compass may watch, with the command that raises the limit in its message ([how many folders](architecture/compass-service/inotify.md#how-many-folders)). |
| `watch.events_lost` | warning | A watched root's watch reported lost changes (an overflow) or ended (a read failed, or the watched folder was removed, renamed or moved, or its volume dismounted), before or during a walk of it (issues #99, #123). Shown as soon as the scanner takes it in, even while the root's scan waits for a drive probe; cleared only by a walk made while one watch stayed whole and quiet throughout. A watch that cannot be armed again turns it into `watch.unavailable`. |
| `journal.unplaceable` | warning | Changed entries the journal reported could not be placed, so the index may be stale there; the next periodic scan reconciles them. Counts the entries. |
| `journal.read_failed` | error | A change journal could not be read; the cursor is no longer valid and a scan of that volume follows, which clears the condition. |
| `store.write_failed` | warning, then error | The index could not be saved (or the cache could not be loaded). A warning at the first failed write, retried on a back-off; an error when it has kept failing for 10 minutes with changes unsaved. Cleared when a save succeeds. Never makes the index incomplete ([§4.4](#44-persistence-failures)). |
| `store.corrupt` | warning | An unusable database was set aside as `index.db.bad` and is being rebuilt. Cleared once the replacement holds the whole index. Never makes the index incomplete ([§4.4](#44-persistence-failures)). |
| `host.data_directory` | fatal | Logged as the service stops (exit code 2), never sent: the data directory cannot be created or protected. |
| `host.configuration` | fatal | Logged as the service stops (exit code 3), never sent: `config.json` cannot be read or is invalid. |
| `host.pipe` | fatal | Logged as the service stops (exit code 4), never sent: the pipe (on Linux the socket) cannot be served, for example the first instance is owned by another process, or another host serves the socket. |
| `host.failed` | fatal | Logged as the service stops (exit code 1), never sent: any other failure. |
| `conditions.truncated` | that of the worst it replaces | Stands for the conditions beyond the bound of a reply; its `count` is the number of occurrences they stand for. |
| `legacy` | warning | Made by a client from a `warnings` string of a service that predates conditions. |
| `service.not_running` | fatal | Raised by the launcher: there is no pipe, so the service is not running. |
| `service.not_responding` | fatal | Raised by the launcher: the service did not answer within the deadline. |
| `service.refused` | fatal | Raised by the launcher: the connection was refused, for example the pipe is not owned by SYSTEM or Administrators. |
| `service.error` | error | Raised by the launcher: a request to the service failed for another reason, for example the service replied with an error. |
| `query.invalid` | error | Raised by the launcher: the query or a filter is invalid. |
| `query.extensions_excluded` | info | Raised by the CLI (and the launcher, #60) before sending: extensions given with `--type` that are not in the category `--kind` names are left out (`compass_core::input`). When none is left, no request is sent and nothing matches. The result is exactly what was asked for, so it never makes a reply incomplete. |
| `query.flag_repeated` | info | Raised by the launcher before sending: a flag typed in the bar more than once, other than `:type` and `:attributes`, which combine (`query_syntax.rs`). The last one counts. Never makes a reply incomplete. |
| `action.failed` | error | Raised by the launcher: opening, revealing or copying a result failed. |
| `update.available` | info | Raised by the launcher and the CLI: the update feed names a newer release ([the launcher's Rust modules](architecture/compass-ui.md#rust-modules), `update.rs`; [compass-cli](architecture/compass-cli.md)). The launcher shows a ready or available update in its window (the update button and the Updates page) and logs it; it notifies only when the check came from the tray, saying it is ready to install, or, for a copy the setup program does not own, where to get it. `compass status` adds it to the status's conditions. Never makes anything incomplete. |
| `update.failed` | error | Raised by the launcher: a check, download or installation of an update the user asked for from the tray failed, or an installation failed after the window hid for the setup, whoever asked for it (on Linux, one that failed after the bar was opened again, or a new version that did not start). A Check now that fails is shown on the Updates page, not notified, and an installation that fails before the window hides is shown there too. An automatic check or download that fails is only logged, as a warning, and retried the next day. A declined UAC prompt or a dismissed question for the password is not a failure. |
| `rates.failed` | warning | Raised by the launcher: downloading the exchange rates for currency conversions failed, or gave rates that are invalid or older than those held ([the launcher's Rust modules](architecture/compass-ui.md#rust-modules), `rates.rs`). Only logged, for the first failure after a success or a start; retried after 15 minutes. Never shown in the window, never makes anything incomplete. |

---

## 6. Threads and locking

| Thread | Created by | Does |
| --- | --- | --- |
| Main / `service_main` | process start / SCM | Startup, then waits for the stop signal and coordinates shutdown. |
| `compass-scanner` | `start_scanner` | **The only writer of the index.** Loading the cached index, full scans, journal replay, watcher updates, store writes. |
| `compass-pipe` | `host` | The accept loop, `Listener::serve`: of the pipe, or of the socket on Linux. |
| `compass-pipe-client` (`compass-client` on Linux; one per connection) | `Listener::serve` | Reads one request, takes the state **read** lock, writes the reply. |
| `compass-search` (at most three in the process) | `SearchIndex::find`, for a ranked search still walking after 1 ms | Walks part of the candidates for the client's thread, under the read locks that thread holds, and ends with the walk ([compass-core](architecture/compass-core.md#search)). Takes no lock. |
| notify's internal thread; on Linux `compass-watch`, one per watched root | `TreeWatcher::arm` | Sends `WatchSignal`s to the scanner through a channel; with inotify it also adds the watches of new folders, and tries again every 15 minutes the folders that failed to be read. |
| `compass-watch-close` (one per watch being closed) | `RootCell` | Closes a retired watch (`TreeWatcher::close`), then tells the root's cell; sends `WatchSignal::Idle`. |
| The system's thread pool | `CM_Register_Notification` (`removal::Guard`) | Runs a guard's callback when its volume is about to be removed ([indexing](architecture/compass-service/indexing.md)): takes only its root's cell lock, closes handles and waits for the watch to close (how long, and what the wait does not bound: [drives](architecture/compass-service/drives.md)); never the state's or the index's lock. |
| A scoped thread per NTFS volume, during a full scan | `seed_ntfs` | Reads the volume's linked names (`read_linked_names`, [§4.2](#42-full-scans)) and returns them to the scanner when it joins; takes no lock. |

There are two locks. The state is one `RwLock<State>`. The search index inside
it is a second `RwLock<SearchIndex>` (the `IndexCell`, [index state](architecture/compass-service/state.md)), shared with the
journals' `VolumeTree`s, which follow each volume's files in it. **The index
lock is taken after the state's, never the other way round**, and searches take
the state's read lock and then the index's read lock (`State::query`). The
second lock exists so that replaying a journal record, which changes what the
index knows of a volume, does not wait for the state: every `VolumeTree`
method takes the index lock for itself, briefly, and the file system is read
between calls.

Readers (searches, status) run in parallel. Write locks are held briefly:
index construction (full scans, partial publishes) happens *outside* the
state's lock, and only the swap happens under it. This is safe because only the
scanner thread modifies the index, so a snapshot it read earlier is still
current when it swaps. A scan's index is already shared with its journals while
it is built, which is why the scanner drops the old journals first ([indexing](architecture/compass-service/indexing.md)).

Incremental `apply_delta` runs under the state's write lock and takes the
index's write lock inside it; its cost is proportional to the size of the
change. Saving a finished scan holds the index for reading while the store is
compared with it. A full scan, or a scan that copies the other volumes,
builds a new index; a scan applied in place ([§4.2](#42-full-scans)) holds the
write lock for what differs, or for the whole unit when it could not be
confirmed.

---

## 7. Security model

The service runs as LocalSystem and can see every file, so its IPC surface is
kept deliberately small. On Windows (Linux is below):

- **Pipe ACL** `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)`:
  SYSTEM, Administrators and the owner have full control; Authenticated Users
  may only read and write pipe data. Ordinary clients cannot create pipe
  instances. Remote clients are rejected.
- **Visibility.** Every local user can search every indexed filename and its
  metadata, including names in folders they could not open. This was an
  explicit product decision. Opening files is still governed by Windows
  permissions, and the IPC offers no content reads and no command execution.
- **Rebuild** requires Administrators membership, checked against the caller's
  identification-level token.
- **Anti-impersonation, both ways.** The client connects at identification
  level, so the server cannot act as it. The client refuses a pipe not owned by
  SYSTEM or Administrators, so a program that grabbed the pipe name first
  cannot pose as Compass. The server refuses to start if it cannot create the
  *first* pipe instance, so it cannot be silently shadowed either.
- **Data and install directories** get protected DACLs: the data directory is
  SYSTEM and Administrators only (it holds the full filename database and the
  log); the install directory is also readable and executable by Users. The
  setup program installs only in `%ProgramFiles%\Compass`, which Users cannot
  write to before that ACL is set.
- **Hostile names.** The CLI escapes control characters in paths it prints.
- **Updates.** The service never touches the network. The launcher and
  `compass status` read the update feed over HTTPS; only the launcher runs
  what it downloads, after checking its minisign signature (and the version
  it is bound to) against the public key built into it, and Windows asks for
  elevation before the setup runs ([the launcher's Rust modules](architecture/compass-ui.md#rust-modules), `update.rs`).
  On Linux it hands the package to the system's package manager through `pkexec`, and the
  system asks for the password ([updates on Linux](architecture/compass-ui-linux.md#updates)). The private key is
  a secret of the release job only (`release.yml`); losing it would leave
  installed copies unable to update.
- **Exchange rates.** For currency conversions the launcher also downloads
  the European Central Bank's daily reference rates over HTTPS (at most
  64 KiB, every 12 hours, unless the `currency` setting is off). They are
  data only: parsed as one day's rates, checked (codes, positive finite
  rates, at least ten currencies) and kept in the user's
  `%LOCALAPPDATA%\Compass\rates.json`; nothing in them is run, and the
  request carries no query or other user data
  ([the launcher's Rust modules](architecture/compass-ui.md#rust-modules),
  `rates.rs`).

On Linux ([IPC](architecture/compass-service/ipc.md),
[the service](architecture/compass-service/host.md#the-service-on-linux)):

- **The service** runs under an account of its own, `_compass`, with two capabilities,
  for reading every folder and for following whole disks. systemd keeps the disks read-only to it but
  for its own folders, closes the devices and the kernel's settings to it, and gives
  it no network sockets. The service itself then gives up the system calls through which
  one of the two capabilities is known to lead to files and processes of others
  ([which](architecture/compass-service/host.md#the-service-on-linux)). Code that someone else
  runs inside it could still read every file. The index
  and the log (`/var/lib/compass`) are open to that account and root alone.
- **Who may connect** is decided by the kernel, from the socket's mode: only the user who
  started it for a foreground host (0600), every account for the service (0666). The
  mode is set before the socket listens.
- **Visibility** ([who sees what](architecture/decisions.md#who-sees-what-on-linux),
  issue #226). root and the members of the `compass` group can search every indexed name and
  its metadata, as every local user can on Windows, and so can any program running as a member,
  without a password. Any other account sees the names in the folders it could list itself,
  and is told and counted nothing of the rest ([how](architecture/compass-core.md#what-an-account-may-see)).
  Such accounts share 32 connections at a time, so that they cannot take the descriptors
  and the memory the scanner needs. The time a search takes is not evened out: it may hint at how much is hidden.
  Accounts are added to the group one by one: `sudo` and `wheel` are not admitted as such (user decision 2026-12-24).
- **Rebuild** requires root or, on a foreground host, the account it runs as
  (`SO_PEERCRED`).
- **Anti-impersonation.** The client reads which account the listening process
  runs as before it sends the query, and refuses any but root and, on the service's
  path, the account that root gave its folder to, or its own user elsewhere. A foreground socket is only ever made in a folder
  of the user's own or where `COMPASS_SOCKET` says, never in `/tmp`.
- **One host per socket**, by a lock the kernel releases with the process. What
  is at the path is removed only when it is a socket nobody listens on.

---

## 8. Testing

Unit tests are a child module of the code they cover (`#[cfg(test)] mod
tests` in each module, in `<module>/tests.rs`):

| Area | What is covered |
| --- | --- |
| core | The compiled query (the bit-parallel edit distance against the table distance on random strings, each kind of edit, patterns longer than a word, stems and extensions against the standard library, the literal text wildcards require, including alternatives and unreadable patterns), that wildcard, extension and stem-signature candidates lose no match against a check of every record, one case folding for every kind of query, bounded growth after trimming, substring/trigram/case behavior, wildcard and filter composition, fuzzy ranking and the completeness of trigram pruning, unknown metadata, local-date semantics, incremental updates and subtree edge cases, exact path rebuilding (separators, `C:\` and `/` roots, UNC), component identity (case, separators, final sigma), paths that differ only in case or in a backslash kept apart under the rule of other systems, in the index and in the store, in-place metadata refreshes, pruning and compaction (every live record's postings and signature checked against its name, before and after compaction, through moves, renames, cut names and mixed changes), batched directory removal and re-creation, tree-based and case-sensitive `--under`, early stop at the limit, ranked searches split over helper threads against the same exhaustive walk, the helpers shared and given back, posting-list encoding, seeking, renumbering and intersection, SQLite round trips, identity-keyed upserts, range deletes, schema replacement, write-ahead-log mode, store faults (a corrupt file, a newer schema) against environment failures, a cancelled load, volume state (renames under way included) saved with the entries and moved by each batch, files known by ID (found at the nodes their records use, a renamed directory taking its names and records along, a parent named before it is known and placed later, every name of a hard-linked file kept until each is removed, a record inserted with its file ID, names that differ only in case, files surviving the removal of their records and compaction, names added in any order), and the differential save (an empty store round trip, only changed rows written, only changed files' names rewritten, notes no longer given removed, the result equal to the index after random changes, the fallback to a rewrite, a kept volume left as stored on both paths), the recovery state (saved with an index, following removals and upserts by path identity, none from a plain save), and the conditions (the serialized form, an unknown severity reading as a warning, a reply without `conditions` reading as legacy warnings, and every code being in the table of [§5.1](#51-conditions)). Plus an ignored one-million-entry benchmark ([BENCHMARKS.md](BENCHMARKS.md)). |
| windows | USN record parsing (including malformed and unpaired-surrogate records), a root's own file reference (and none for a root that is a junction), when an opened root is on its drive's volume, file layout parsing (only files with several names, never a DOS alias, names past the buffer), the `FSCTL_*` codes against the Windows SDK, when a journal continues from a cursor, file-ID resolution, the batch directory listing (file references, hard links sharing an ID, listed metadata against a metadata read, metadata by file ID, a junction read by ID being no directory, each directory's entry before its contents, a directory's own metadata taken only from the directory listed, directories larger than one buffer, paths beyond `MAX_PATH`, a listing without file IDs), paths and a directory opened as they are spelled, a directory replaced between its listing and its open (by a junction, below one, by a file, by another directory), a start below a root (behind a link, below a root that denies its listing, a root spelled differently), walker exclusions (case-insensitive, below a directory), symlinks and junctions, missing roots, cancellation, non-Unicode names. Plus two ignored live NTFS tests that need elevation (enumeration and the journal; the file layout's names of a hard link; a journal buffer ending between the two records of a rename). |
| service | Frame round trips and malformed sequences, chunk frames against the message type's own JSON and against the frame limit, request framing, delta ordering, completeness rules (the loading state, which conditions ask for a scan, that denied paths leave the index incomplete but resumable and settle when read, and that info and the store's conditions never make the index incomplete), the bounds on the conditions of a reply, the store's retry back-off and its escalation to an error, the per-path schedule of the denied-path retry, a resumed index getting its saved unreadable paths back, denied paths saved as recovery state by a delta without marking the index not resumable, denied files saved as the unlisted folder that holds them, the host's exit code and code per cause, a root that is a link as a unit of its own (told from a folder, its name ending in a space or not, scanned beside its drive with the drive's rows, names and journal left as they are, scanned with the drive that holds it, scanned again when a folder above it goes and comes back, leaving and coming back with its drive), tree derivation over the index, hard-link bookkeeping (names adopted from the file layout only for known files), entries indexed and named in one step from a walk, change tracking, restoring a tree from its names into an index that already holds the records (sharing their nodes), the index not growing without bound when a node is renamed many times, the cache at start (published when healthy, set aside when corrupt or from a newer version, left alone and retried otherwise, interrupted by a stop), journal replay against real temporary directories (short-lived and renamed directories, a directory renamed below a parent only the file system knows, one the tree never knew, one of unknown origin, unknown parents and how they are settled, files awaiting deletion, scope, stat caching, directories whose entries changed read again by file ID after the buffer (create, delete, a rename split across buffers, hard links, an excluded entry, out of scope, read once, below a removed path, replaced at its path, no longer a directory or unreadable, without a row, a hard link first seen in its record, a volume root, a buffer a stop cut short abandoned), non-Unicode names, names Windows would rewrite (one ending in a dot beside its twin, in a folder ending in a space, `nul`, a folder renamed to one ending in a dot), a moved directory's records following it and being indexed afresh, a directory moved where no path leads losing its records, and real hard links: added, written through either name, renamed, removed under a record naming another name, last name deleted), a volume saved and restored with its names and position, a rename under way saved with the position and finished after a restart, batches saved with their names and position and their unit's resumable mark, partial publishes, units (roots grouped by volume, the exclusions that matter to one, what is due and what a scan settles unit by unit, a resumed unit complete while another is still to be scanned, a scan of one unit keeping the others as they were, on Linux names that differ only in case or in a backslash indexed, removed and excluded apart, a tree copied into another index, something outstanding on one unit marking only it, scan plans), indexing a volume from its walk (vanished MFT names dropped, walk-only hard-link names registered and read from the file, a file whose other name is outside the roots read from the file, names directly in a root not taken for second names), the scope note of a unit, watch targets, path identity, prompt scanner shutdown, tests of the pipe and the socket alike (a silent service under a total and an idle limit, a reply that drips, nothing read or written past the deadline, early disconnects, concurrent clients, the listener's reports), of the pipe (a second host refused before it serves, a silent client, one that does not read its reply, rebuild authorization, owner verification), and of the socket (where it is, one host per path whatever is found there, its mode, a full queue, a silent client, a reader slow to take a large reply, a prompt stop with its file gone, which accounts are trusted and may rebuild), and which system calls the Linux service refuses itself. Plus ignored tests: hard links against the real journal and a whole restart (scan and save, changes while nothing runs, resume, replay, comparison with the disk, directory times included, after a replay stopped mid-buffer saved nothing), both needing elevation; a memory breakdown of a whole volume (elevated; it follows the scan pipeline: the early index, the index the walk builds, and the names adopted from the early one); and the peak memory of the scan pipeline on a real directory tree (no elevation). |
| log | The size cap and rotation to one old copy, and the line format with and without a code. |
| launch | Both argument grammars, the options each management action accepts, and the installer/launcher contract. The setup program's hidden operations, and that `compass service` does not take them. |
| compass-ui | `shell`: the identifier and main binary name in `tauri.conf.json` are the ones `compass_service::startup` uses. `search`: typed text becomes a ranked request for files and folders, nothing typed sends nothing, every built request passes the core's validation with fuzzy on (wildcard queries included), a missing pipe, a silent service and other failures are told apart, a reply serializes to the flat shape the page reads, only the newest waiting search and the newest waiting probe run (a search first), a probe tells an unreachable service from one that answers by the error's type, and a probe's reply serializes flat. `layout`: placement and fitting at several screen sizes and scales, and the alert's height and placement. `settings`: defaults, invalid fields, the `limit` cap, a created file, hotkey normalization and fallbacks, installed copies. `actions`: a missing item reported without asking the Shell, full paths only, the working directory, the clipboard text, the apartment left as found. `shell_icon`: request parsing, cache keys, the LRU, the deduplicated newest-first queue, a full queue, a slow extraction given up and not retried, the cap of abandoned workers (all with a fake extractor), and one real extraction. Ignored: the clipboard round trip, which would overwrite the clipboard, and two `windows::apps::shell` tests that read this machine's Start menu, packages and aliases (`live_catalog_on_this_machine`, `live_results_on_this_machine`). |
| ui page | Not unit tests of Rust: `ui/scripts/check-search.ts` drives the state machine (`search.ts`) and the path helpers through 48 scenarios (stale replies, the deferred Enter and what drops it, the selection rules, the retry and its backoff, stale rows under an error, the fatal screen and its gate, the probe, what the status region says), `ui/scripts/check-settings.ts` the settings view's, `ui/scripts/check-index.ts` the Index status page's (its questions and pauses, what it says of an answer, the widths of the bar, the needle), and `ui/scripts/check-icons.ts` checks that the icon lookup returns files that exist and the type labels. Both run under plain Node (`node scripts/check-search.ts`, `npm run check-icons` from `ui/`). |
| launcher window | `ui/scripts/window/` drives the real release window through WebView2's DevTools port, without injecting keystrokes: `check-window.mjs` (sizes, focus, no menu mode on Alt, rows, keys, mouse, states, the error row, stale rows and arrow selection, failed actions, Esc, reopening; `keymenu.ps1` posts the window message a lone Alt press produces), `check-service.mjs` (the fatal screen: not running, an application query, an empty query, the bar before the screen on show, not responding, recovery), `check-actions.mjs` (the real open, reveal and copy path, and the history they record), and `bench.mjs` and `memory.ps1` for [BENCHMARKS.md](BENCHMARKS.md). By hand on the development machine, not in CI ([DEVELOPMENT.md [compass-windows](architecture/compass-windows.md)](../DEVELOPMENT.md#checking-the-real-window-without-keystrokes)). |
| install | Purging a data or install directory: which commands an installation owned by the setup program refuses, and when its Installed apps entry names the install directory. full removal, idempotence, keeping only the running executable, and never following junctions out of the directory, nor through a directory that is itself a junction. The `PATH` entry: added once however an existing entry is spelled (case, quotes, trailing separator, `%VAR%` references), removed without touching other entries, and the raw registry value's type and unexpanded entries kept (against a scratch key of the current user). The launcher's startup entry: its quoted command and target, written once and followed when the executable moves, a Task Manager switch-off kept, both values removed when disabled, and removal only from user hives where it starts the removed executable, however that is spelled, leaving `_Classes` hives and other programs' values alone (against scratch keys). Ending the processes running from an executable, but not a namesake elsewhere. |

`scripts/smoke-test.ps1` uses already-built binaries (`-BuildDir`, by default
`target\debug`). It starts an isolated, hidden
foreground host on a private pipe and data directory, then drives the real CLI
through search, fuzzy matching and filters, file creation, a directory rename,
deletion, and reconciliation after the host was down while files changed.
`scripts/smoke-test.sh` does the same on Linux
([DEVELOPMENT.md](../DEVELOPMENT.md#the-smoke-test)).

CI (`.github/workflows/ci.yml`) runs formatting on Ubuntu, Clippy with
warnings denied, the tests and the smoke test on Windows, the same for every
crate on Ubuntu (the launcher without its window, and in a job of its own with it, where
`scripts/launcher-test.sh` uses the real window in an X server of its own), and the page's checks. A pull request runs only the jobs its changed
paths need, for the crates they touch and their dependents
(`.github/ci/changes.mjs`), and smoke-tests debug binaries. A push to `main`
runs everything and builds the setup program, smoke-tests its release
binaries, upgrades the latest published release with it, silently and as the
launcher's updater runs it (`scripts/upgrade-test.ps1`), then installs the
setup silently on the runner, runs it again over the installation and
uninstalls it (`scripts/setup-test.ps1`;
[DEVELOPMENT.md [compass-core](architecture/compass-core.md)](../DEVELOPMENT.md#what-ci-runs)).

The rest of the installed service (NTFS journal replay, crash recovery,
rebuild, purge, the setup's pages and the updater's own steps) is checked
by hand on a disposable VM, as described in [DEVELOPMENT.md [compass-cli](architecture/compass-cli.md)](../DEVELOPMENT.md#6-testing-the-installed-service).

---

## 9. Known limits and direction

- **A file held open while it is written can lag until it is closed.** A
  full scan takes sizes and times from directory listings, except for files
  with several names and names the walk missed, which are read individually
  ([§4.2](#42-full-scans)). A directory's copy of an open file's values may
  be those of its last close, or older. Replay reads a file through a handle
  (`entry_from_path`) when it applies a record about it, which queries the
  file's own metadata and can see a newer size than the listing; but NTFS
  coalesces a file's changes and writes a record only at the first change of
  each kind since its last close and at its close, so between those nothing
  reads it again. A log, a database or a
  virtual disk kept open can therefore show an old size and modified date for
  as long as it stays open, and a rebuild is no reliable refresh, since it
  reads the same listings. The last-write time itself is not guaranteed to be
  updated before the writing handles close ([File
  Times](https://learn.microsoft.com/en-us/windows/win32/sysinfo/file-times)).
  On the test VM the journal held batches of `Close` records 30 minutes
  apart, of unestablished origin; a test file kept open across one was not in
  it, so nothing bounds the lag
  ([BENCHMARKS.md](BENCHMARKS.md#files-held-open-while-written-2026-12-10)).
  Re-reading by ID, on a timer, the files with a data change and no close
  yet, and reading every file by ID during scans, were weighed and declined
  (user decision 2026-12-10): the limit is documented for users instead.
- **The early name publish** ([§4.2](#42-full-scans)) lacks second hard-link names until the
  metadata walk finishes, because MFT enumeration reports one name per file.
- **Nothing reconciles a healthy index.** A resumed index is only ever as
  right as journal replay made it. Outstanding conditions make it scan again,
  and a resumed index was identical to a rebuilt one over half a million
  entries on the test machine, but an error that left no condition behind
  would stay until a rebuild.
- **Paths denied to the service stay unread until someone changes their
  permissions.** They are saved with the index and restored when it is
  resumed, so a restart does not scan again, and the scanner reads just them
  again, an hour after it first sees each and then daily ([§4.3](#43-live-updates)). Until then
  searches answer `complete = false`. The retry timers are in memory: a
  restart starts them again, so each path is retried an hour after the start.
- **The installed service is validated by hand, not automatically.** A
  whole-drive run on a VM (392k entries; see [BENCHMARKS.md](BENCHMARKS.md))
  covered install, NTFS replay, update bursts, restarts, crashes, a reboot,
  standard-user access, journal replacement and purge; a later run (510k
  entries) covered cache faults, resuming after changes made while stopped,
  a killed process, a deleted journal, a changed configuration, and resuming
  at the automatic start after a reboot. A third (2026-11-25, up to 1.28
  million entries) covered several volumes, reused file IDs, journals that
  discarded records while stopped and while running, swapped drive letters,
  an exFAT volume, and volumes detached and attached again. The smoke test
  covers foreground mode only.
- **Drives that come and go are followed by polling** (issue #94), every
  5 s, so a drive is noticed a few seconds after it changes, and a removal
  up to about 10 s later (two probes). A journal-less volume removed and
  connected again entirely between two probes goes unseen, and its old
  watch may report nothing since; and the scanner probes between its other
  steps, so a long scan delays the probes. Until a removal is confirmed,
  the drive's entries are still served and the index can still say it is
  complete, as between any removal and the next probe. A departed drive is
  resumed when it comes back on any letter where what is configured is what
  was on its old one (#39), and a watched one is always scanned. An exact
  sector clone in a volume's place is taken for it, and a serial that a
  format writes again by chance would make a reformat that kept the GUID go
  unseen (Microsoft documents no collision rate).
  A unit whose drive changed while it was read
  stays indexing until a probe can tell its volume is there or gone, so a
  letter that stays unreadable keeps it so.
  A watched drive is released when it is to be safely removed (issue #104,
  [indexing](architecture/compass-service/indexing.md)), except when a walk or subtree read of it is in progress at that
  moment, or the watched root leads to another volume (a junction or a
  mounted folder) or to none (a share): the removal is then refused, and
  works again once the read is done. Windows itself may refuse one for a
  few seconds after a burst of writes, with no handle of Compass's open.
  An NTFS volume without a journal is walked and watched when none can be
  created for it (removable, read-only, `create_journals` off; [indexing](architecture/compass-service/indexing.md), issue #95).
- **A listed root that is a link is not followed through a journal** (a
  junction, a symbolic link, a mounted folder, or a folder under one; issue
  #211, [indexing](architecture/compass-service/indexing.md)). It is walked at each start and every 15 minutes, and
  watched in between, so what a watch misses waits for the next walk.
  - Whether a root is a link is told at the start and when its drive comes
    back. A folder that becomes a link, or a link that becomes a folder, while
    the service runs is treated as it was until then.
  - Its watch keeps a folder of the volume it leads to open, so that volume
    cannot be safely removed meanwhile.
  - When a folder above it is renamed, moved or replaced, its rows leave and
    the root is scanned again a moment later. A search between the replay
    of the rename and the commit of its batch can briefly find them at the
    renamed path.
  - A watch follows the folder it was opened on, not its name. On a drive that
    is watched, not journaled, a link replaced under its own name is not
    noticed (what the drive's watch reports of the link itself is skipped),
    and a folder replaced above it only through the rows that leave with it.
    The 15-minute walk reads what is there now; the link's watch may stay on
    the old folder until the service restarts.
  - When the drive that holds the link has no journal either, its scans read
    the link too, and copy the other volumes instead of changing the index in
    place.
  - While the drive's saved entries are hidden at a start or a return, the
    link's are hidden with them.
- **A created journal is as small as NTFS makes it.** On the volumes
  measured under 64 GB (300 MB to 12 GB), the 32 MiB journal Compass asks
  for came out at 1 to 4 MiB ([indexing](architecture/compass-service/indexing.md)), so heavy churn while the service is stopped can pass the journal's
  first record, and that volume is scanned at the next start.
- **A large change still copies the other volumes.** A scan of some volumes
  is applied to the live index in place only within 200,000 records and names
  ([§4.2](#42-full-scans)). Past that, and for a rescan of a volume with more
  than 100,000 known names, the kept volumes are copied into a new index, a
  cost that grows with everything indexed (about 2.5 s for 1.14 million
  entries).
- **Live updates wait for a running scan** to finish (about 10 s
  for a 500k-entry drive, a few seconds for a scan of a small volume). Full
  scans are rare now: the first start, a rebuild, a changed format, or
  everything outstanding; a scan of one volume follows a lost journal, a
  changed configuration of that volume, or something outstanding on it.
- **A full scan still reads the whole store.** It writes only what differs
  from the index (`Store::save_index`, [the store](architecture/compass-core.md#store-the-sqlite-cache)), but it reads every stored row
  and looks its path up in the index, and a first save, or one after more
  than 100,000 rows went stale, writes everything (about 2.2 s for 510k
  entries into an empty store; the database is 218 MiB). When the store is up
  to date, or about 1,100 paths differ, the save takes about 1 s.
- **Entries are still keyed by path.** The file names and journal positions
  that restarts resume from are saved beside them ([the store](architecture/compass-core.md#store-the-sqlite-cache)), not merged with
  them. In memory the names are no longer duplicated: the `VolumeTree` is a
  handle on the index ([the search index](architecture/compass-core.md#searchindex-indexrs-postingsrs), [indexing](architecture/compass-service/indexing.md)).
- **Two reads can still go through a link put in place during them.** A walk
  of a local volume, or any walk on Linux, never follows one below its root
  ([the walker](architecture/compass-windows.md#the-directory-walker),
  issues #120 and #219). On a Windows network drive the server follows
  junctions itself, whether the root is written as a share or as a mapped
  letter. The metadata of a single name (a journal record's file, a name the
  walk did not list and, on Windows, a walk's start that is not a directory)
  is read by path, so a parent replaced by a
  link at that moment can give it the size and times of another file; no name
  is learnt that way (user decision 2026-12-21).
- **On Linux who sees what is decided by mode and ACL alone** (issue #226): SELinux, AppArmor,
  the ACLs of NFSv4 and capabilities other than root's are not asked. Where no watch follows a root, a change of
  a folder's permissions counts from the next walk, and elsewhere once a scan that is running has ended.
- **One account can slow the others down** (Linux and Windows): it can keep asking for searches that take as long as
  [a search may](architecture/compass-core.md#how-long-a-search-may-take), 10 to 15 s, while the scanner and the others wait.
- **On Linux some changes give no event**: those made by another machine on a
  network file system or, until the file is closed, through a memory map. A tree
  watched folder by folder, within a limit of the system, has the 15-minute walk to
  find them ([known limits](architecture/compass-service/inotify.md#known-limits)). A
  disk followed whole has not, until the next start
  ([known limits](architecture/compass-service/fanotify.md#known-limits)).
- **Two watch failures are not reported by notify 9.0.0** (Windows): a read that fails
  with access denied and is silently started again, and a read cancelled by
  someone else, which leaves the watch dead until its drive goes or the
  service restarts. The 15-minute walk still reads the folder. Both were
  produced only by fault injection; a fix is proposed upstream in
  [notify-rs/notify#1129](https://github.com/notify-rs/notify/pull/1129),
  still open ([drives](architecture/compass-service/drives.md), issue #123).
- **On Windows path identity is case-folded** for every path, so two names
  that differ only in case, which a folder made case-sensitive can hold, are
  one record ([path identity](architecture/compass-core.md#path-identity)).
- **Clients collect all results in memory** before printing; framing streams
  the reply, but the CLI does not.
- **A multi-word query with typos can walk every name.** When the names
  holding every word as typed cannot fill the limit, a ranked multi-word
  query with a fuzzy word checks the remaining names one by one, so a typo
  in every word (or in the first one, while the rest is typed) takes about
  18 to 31 ms on 1.35 million names split over four threads, and 60 to 120 ms
  on one: with two or three logical processors, or while other searches use
  the helper threads. Narrowing the typo rules or adding a
  word-start index was declined for now (user decision 2026-12-19,
  [several words](architecture/compass-core.md#search)).
- **Memory.** The index, the volume's namespace included, costs about 136
  bytes per entry (68.5 MiB for 528,141 entries, measured in 2026-12; at 180
  bytes per entry, 87.2 MiB for 509,576 entries, the service idled at about
  110 MiB private on that drive). The `VolumeTree` used to hold another 34.5
  MiB for 422,498 MFT records. The merge of the tree into the index
  (Everything keeps one structure keyed by file reference number) removed that
  duplicate of the names of indexed files; its price is a 32-byte node
  instead of 24 (about 4 MiB), a file-ID table per volume (2.5 MiB), a node
  for each file outside the indexed scope, and file IDs inside the portable
  core (opaque 64-bit numbers there). What remains is mostly the trigram
  postings (24% of the index) and names (21%). A resumed start peaks about 54
  MiB above where it settles, while the saved names are placed in the index
  (measurements in [BENCHMARKS.md](BENCHMARKS.md)).
- **Linux:** every module of the service that does not need Win32 is
  outside `windows/`, and builds and is tested on Linux, where every root is
  walked and watched ([the platform module](architecture/compass-service/README.md#the-platform-module)).
  The foreground host runs there, on the home folder by default, and the service
  under systemd, on every disk of the computer; both are reached
  over a Unix socket ([IPC](architecture/compass-service/ipc.md)). There is no
  NTFS-style journal to rely on there, so every start reads everything again.
- **Content search** (local embeddings) is a later, separate pipeline. Its
  authorization must not inherit the "everyone sees every filename" decision.

Planned work and its priorities are GitHub issues in the project "Compass'
features": among them #43 (memory) and #47 (content search).
