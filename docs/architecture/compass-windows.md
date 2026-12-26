# `compass-windows`: filesystem adapters

Everything here is in `crates/compass-windows/src/`; `lib.rs` only declares the
modules and re-exports their public items. The public functions are portable
signatures; each module keeps its Win32 implementation in a `cfg(windows)`
child, `windows.rs`, beside the portable part and its non-Windows stub, or,
for the walker, its Linux counterpart, `linux.rs`:

- `walk.rs`: the portable directory walker (`scan*`, `ScanResult`, `FileRef`,
  `FileStat`, `unreadable`, exclusions, `entry_from_metadata`, which the
  service uses too); `walk/windows.rs` is its batched Win32 listing and
  `FileIdReader`, `walk/linux.rs` its Linux listing ([below](#the-walk-on-linux)).
- `volume.rs`: drives, mounts and volume identity (`logical_drives`,
  `discover_roots`, `mount`, `volume_identity`, `volume_root`);
  `volume/windows.rs` probes them.
- `mft.rs`: NTFS enumeration and file IDs (`enumerate_*`, `NtfsRecord`,
  `VolumeSnapshot`, `path_from_file_reference`, `file_reference_number`);
  `mft/windows.rs` reads the MFT and the file layout and builds the subtree
  entries.
- `usn.rs`: the journal types, `usn_reason`, `volume_device`, and querying,
  creating and replaying the journal; `usn/windows.rs` holds those calls and
  the USN record parser that the MFT enumeration and the walker also use.
- `ffi.rs` (Windows only): the kernel32 declarations, the `repr(C)` layouts,
  the control codes and other constants, `OwnedHandle`, opening a volume or a
  path, wide strings and the byte readers shared by the rest, and `verbatim`
  (below), its one public function.

## Paths read as they are spelled

Windows rewrites an ordinary path before it opens it: it drops the dots and
spaces a name ends in, and takes a name such as `nul` for a device. NTFS
holds such names all the same (made through a `\\?\` path, by Git Bash, by
another system), so an ordinary path to `report.txt.` finds nothing or, worse,
`report.txt`, and one to anything in `folder.` is looked up in `folder` (issue
#212). `verbatim(path)` is the `\\?\` form of an absolute path (`\\?\C:\...`,
`\\?\UNC\server\share\...`), which skips that rewriting; the file system still
looks names up without regard to case. Whatever reads an indexed name by its
path passes it through `verbatim`: the walker (its start and root, and the
directories below a share) and, in the service, `entry_from_path`,
`read_into`, `watched_delta`, `Scope::link_above` and `through_a_link`. On both
systems it also turns the text of a path into the path itself, for names that are
[not Unicode](compass-core.md#names-that-are-not-unicode-nativers); on Linux that is
all it does.

It is applied to every path, not only to names that look special: which names
Windows rewrites depends on its version, and a second try after "not found"
would not notice the wrong file. The `\\?\` form exists only for the call;
the paths indexed, compared and reported stay ordinary ones. A configured
root is already spelled as Windows opens it (`std::path::absolute`, when the
configuration is read). A root written as a device path (`\\.\C:\...`) is left
as it is, so the names below it are still rewritten.

## The directory walker

`scan_with_cancel(roots, exclusions, cancel) -> ScanResult` walks each root;
`scan_each` hands every entry to a callback instead of collecting them, and
`scan_each_with_refs` adds each entry's `FileRef` (its file ID and its
directory's) where the file system gives one. A root that is a directory
has one too, read from its USN record (`FSCTL_READ_FILE_USN_DATA`) on the
handle the walk lists it through, so the names directly in it are known as
the walk's own when the enumeration's are taken over ([§4.2](../ARCHITECTURE.md#42-full-scans), issue #53).
Two roots have none: a volume's root, which the index registers by its ID
anyway, and a root that is a link, because its handle is the target's and
the target's ID is not that of the root's name. In a linked root, the
entries directly in it are therefore still taken for second names of their
files and read again by ID.

File references are reported only for what is on the volume of the root's
drive letter (issue #211): file IDs mean something on one volume only, and the
caller puts them in the tree of the drive named by the path. `is_on_drive`
compares the volume GUID in the final path of the root's handle
(`final_path`, `ffi.rs`) with that of the drive (`volume_guid`), once per
root, on the handle the walk lists; when they differ or one cannot be read,
the same rows come without references. No link is followed below the root, so
the answer holds for the whole walk. The service gives linked roots a unit of
their own that asks for no references ([units](compass-service/indexing.md)); this
check covers a root that became a link since.

On Windows a directory is read in batches: `GetFileInformationByHandleEx`
with `FileIdBothDirectoryInfo` returns the names, sizes, timestamps,
attributes and file IDs of as many entries as fit a 64 KiB buffer, and no
entry is opened. (The previous walker opened every entry to read its
metadata: about half a million opens on a Windows volume.) Entries are
reported directory by directory: the files and links in a directory, then
each subdirectory in turn, its own entry just before its contents. A
directory's entry therefore always comes before anything in it, though not
necessarily before what is in an earlier sibling. A file system that cannot
list with file IDs falls back, per directory, to `FileFullDirectoryInfo` on
the same handle: the same rows and reparse tags, without file references.

A directory is listed first and opened later, and in between a link can be
put at its name or at that of a directory above it (issue #120). So only the
root is opened by path. Every directory below it is opened by
`open_directory_below` (`ffi.rs`): one `NtOpenFile` of its whole relative
path from a handle on the root that is kept for the walk (`Anchor`), with
`OBJ_DONT_REPARSE`, by which Windows refuses a junction, a symbolic link or a
mounted folder in any component. The refusal, like a directory that is gone
or has become a file, leaves the row its parent's listing gave and nothing
below it, with no condition. Opening with `FILE_OPEN_REPARSE_POINT` would
check the last component only. The other points of that open:

- Filters that serve their own reparse points still do. Folders of a cloud
  provider that are filled on demand gave the same rows and asked the provider
  as often as when opened by path, as SYSTEM too (tested 2026-12-21 with a
  Cloud Files provider of our own). A folder that a filter redirects
  elsewhere, as a bind link does, should count as a link (not tested).
- `NtOpenFile` adds no access of its own: without `FILE_READ_ATTRIBUTES` the
  directory lists, but its own metadata cannot be read.
- An ordinary directory put at the name is listed, since it is what is at
  that path (user decision 2026-12-21). What is in it carries the file ID the
  listing gave for the directory it replaced, until the journal, the watcher
  or the next scan corrects it.
- On a network drive the server follows junctions itself, so the client cannot
  refuse them. Below a root written as a share (`\\server\share`) directories
  are therefore opened by path as before; behind a mapped letter they are
  opened from the root's handle, with the same outcome.

The listed metadata is the directory's own copy. NTFS refreshes it when a
file is closed, and for a file with several names only in the directory the
file was changed through. So a file that stays open while it grows may list
its size and times as of its last close, or older, where a read through a
handle queries the file's own metadata and can see a newer size
([BENCHMARKS.md](../BENCHMARKS.md#files-held-open-while-written-2026-12-10);
its last-write time may still lag until the writing handles close, [File
Times](https://learn.microsoft.com/en-us/windows/win32/sysinfo/file-times)),
and a hard link changed through another name lists stale values;
`FileIdReader::metadata` reads the file's own record by ID
(`OpenFileById`), and the NTFS seed uses it for files with several names
([§4.2](../ARCHITECTURE.md#42-full-scans)). A subdirectory's copy lags too: adding, removing or renaming an
entry in it changes its own times, but its parent's copy only when something
next opens and closes it (seen on a test volume; on the system volumes tried
the copy was current, so the walk cannot rely on either). So a
subdirectory's entry takes its times and attributes from its own record,
read (`GetFileInformationByHandle`) on the handle the walk opens it by to
list it, when that read succeeds and names the directory listed: the file
ID the listing gave, on the volume of the root. Otherwise the listed copy
stays (issue #110).

- **It does not follow symlinks or junctions** below a root (a root that is
  itself a link to a directory is followed). A walk that starts below a
  root, `scan_below_root`, keeps that rule: when its start is a link, the
  start is reported as an entry and nothing below it is walked, as a walk of the
  root lists it (issue #126). Excluded subtrees are pruned
  before being entered (exclusions are compared as lexically absolute paths,
  folded with `fold` as path identity is; only directories with an exclusion
  below them check their entries at all).
- **It reads metadata only**, never file contents, so it does not trigger
  downloads of cloud placeholder files.
- **Files that disappear mid-walk are silently skipped** (a normal race). A
  missing *root* is reported as a warning.
- **A name that is not valid Unicode is listed like any other**, as its text
  ([names that are not Unicode](compass-core.md#names-that-are-not-unicode-nativers)).
- **It checks the cancel flag between entries** and returns early with
  `cancelled = true`.

`ScanResult` carries `entries`, `warnings` (coverage gaps, as `Condition`s) and
`cancelled`. A path that could
not be read is a warning made by `unreadable(message, path, io_error)`, whose
code is `scan.access_denied` when the error is `PermissionDenied` and
`scan.failed` otherwise: access denied lasts until someone changes the
permissions, so it is saved as recovery state and retried path by path, not by
full scans ([§4.3](../ARCHITECTURE.md#43-live-updates)).
`discover_roots()` returns the fixed drives that have drive letters, from
`logical_drives()` (every assigned letter with its `DriveKind`; an error, not
an empty list, when `GetLogicalDrives` fails; always empty outside Windows). `volume_identity(root,
with_journal)` says which volume is mounted at a drive root: its volume GUID,
its root directory's file ID and, when asked (it needs administrator rights),
its `JournalState` (`Active(id)`, `Absent` when the file system says there is
none, `Unknown` when the query failed). It fails when the root cannot be
opened. The service polls both to follow drives that come and go ([indexing](compass-service/indexing.md)).
`dos_device(root)` is the device a drive letter leads to now (the first entry
of `QueryDosDeviceW`), which needs no open, or `None`.

Probes tell "nothing there" from "cannot tell", and the service acts only on
the first. `DriveKind` is `Fixed` (`DRIVE_FIXED`), `Removable`
(`DRIVE_REMOVABLE`, USB disks included), `Other` (network, optical, RAM disk,
and a letter with no root directory, where nothing is mounted) or `Unknown`
(`DRIVE_UNKNOWN`: no evidence). `mount(root, with_journal)` returns
`Mount::Mounted(VolumeIdentity)`, `Absent` (`mount_error_state`: the root is
not found, not ready or holds no recognized file system) or `Unknown`
(access denied, which alone sets its `denied`, a volume locked for a check,
...); `volume_identity` is the
same call with `Absent` and `Unknown` turned into errors. In a
`VolumeIdentity` the serial number and the root's file ID come from one call,
so never one without the other; `guid` is `None` for a drive without a volume
name (a SUBST drive) or when the lookup fails; `journal` is
`Unknown("not queried")` unless asked for. `JournalState::Absent` is only a
journal that is not active or is being deleted, or a file system without
journals (`journal_error_state`); every other failure, access denied when not
elevated included, is `Unknown`.

`scan_each` and its variants return an empty `entries`, so a caller building
an index never holds the whole walk. `scan_below_root(root, start, ...)` reaches
`start` from a handle on `root`, opened for its attributes only, since a root
may deny its listing and still lead to directories that can be listed. It
fails when `start` is not below `root` by path identity. When that open meets a
link, at `start` included if it was put there after its metadata was read, it
returns `start_refused` and no entry: nothing was read, so nothing is settled.
A start that is not a directory is not opened: its entry comes from metadata
read by path on Windows, on its parent's handle on Linux.
Times are Unix seconds, rounded toward the epoch like the standard
library's `SystemTime`.

### The walk on Linux

`walk/linux.rs` keeps the same rule with Linux's own calls (issue #219), taken
from `rustix`, whose wrappers are safe: only the root is opened by path, and
every folder below it by one `openat2` of its whole relative path from the
root's handle, with `RESOLVE_NO_SYMLINKS`, by which the kernel refuses a
symbolic link in any component. `O_NOFOLLOW` would check the last one only. As
on Windows a refusal and a folder that has become a file
leave the row the listing gave and nothing below it, with no condition, and an
ordinary folder put at the name is listed. A folder that is gone has no row. A mount is not a link and is walked.

- A folder is listed with `getdents64` into one 64 KiB buffer, and each entry
  is read with `statx` by its name on the handle being listed. So its
  metadata is that of the folder listed, even if another one, or a link, has
  taken the folder's path since: this is the read by path that Windows avoids
  by taking the metadata from the listing.
- A folder's row is given as the folder is opened, before those of anything below it. It is read
  from that handle: who may open the folder ([`Access`](compass-core.md#what-an-account-may-see)) is so what held just
  before its names were read. The ACL is the extended attribute `system.posix_acl_access`,
  1.3 µs per folder; `ENODATA` and `EOPNOTSUPP` mean that there is none, any other error that nobody
  knows. The row that the parent's listing gave serves only for a folder that cannot be opened, or is
  a link or a file by then, and says nothing of who may open it.
- A root that is a link keeps the link's own row, which is no folder: what leads to its target
  is not read, so nobody is told what is below it but who sees everything.
- A file's row has its inode, and `linked` if `statx` counts more than one name
  ([what for](compass-core.md#the-other-names-of-a-file-on-linux)). A folder has neither: its count is 2 or more.
- `entry_from_metadata`, for a name read on its own, reads the ACL by path (`access_of`).
- An excluded entry is left out before anything asks about it: it may be a
  mount that no longer answers, and even `statx` would wait for it.
- The root is held with `O_PATH`, which needs no permission to list it, and a
  start below it is read by its name on its parent's handle, held the same
  way. So a start can be walked below folders that may be entered and not
  listed. A link or a file met on the way to the start sets `start_refused`; a
  root that cannot be opened is a condition, whatever the reason.
- `openat2` needs Linux 5.6 (2020), and there is no second way to walk: one
  open of the root itself tells whether the call exists. Where it does not, or
  a sandbox refuses it (`ENOSYS`, `EPERM`), the root is not walked and one
  `scan.failed` says so. Docker's default profile allows it.
- An encrypted folder that is locked keeps its row and is not listed: its names would be
  encoded. The walk returns the topmost encrypted folders it met, locked or not
  ([encrypted folders](compass-service/encryption.md)).
- `created` is unknown (`None`) where the file system keeps no birth time.
  Times before 1970 are rounded toward it, as `entry_from_metadata` does.

## The NTFS backend

These need a raw volume handle, which in practice means running as SYSTEM or
an elevated administrator:

| Function | Win32 mechanism | Used for |
| --- | --- | --- |
| `volume_root(path)` | Drive-letter parsing | Grouping roots by volume (`C:\`). |
| `enumerate_volume(path, cancel)` | `FSCTL_ENUM_USN_DATA` over the volume, in 1 MiB buffers | Reading every MFT record: `(file reference number, parent reference, name, attributes)` for the whole volume in seconds. Returned as a `VolumeSnapshot`. It reports one name per file, the first: never a hard link's others. |
| `enumerate_linked_names(path, cancel)` | `FSCTL_QUERY_FILE_LAYOUT` with `QUERY_FILE_LAYOUT_INCLUDE_NAMES`, in 1 MiB buffers | Every name of each file that has more than one, as `NtfsRecord`s; DOS 8.3 aliases (names in the DOS namespace only) are not names of their own and are left out. About as fast as `enumerate_volume` (0.94 s against 0.79 s for 476,000 files). |
| `query_usn_cursor(path)` | `FSCTL_QUERY_USN_JOURNAL` | The journal's ID and next USN: a "you are here" bookmark. |
| `query_usn_journal(path)` | `FSCTL_QUERY_USN_JOURNAL` | The same query with the oldest record still held as well (`UsnJournal`). `UsnJournal::continues(cursor)` says whether reading can go on from a saved cursor without missing a record: same journal ID, cursor not older than the first record and not beyond the next. Resuming at start ([§4.1](../ARCHITECTURE.md#41-startup)) relies on it. |
| `journal_not_active(error)` | The typed `UsnQueryError { code }` that `query_usn_cursor` and `query_usn_journal` errors carry | True only for exactly `ERROR_JOURNAL_NOT_ACTIVE` (1179): a missing journal. A journal being deleted (1178), access denied and every other failure are not. It is what lets the service create a journal (issue #95). |
| `volume_device(guid)` | Pure string handling | The `\\?\Volume{GUID}` path of a volume, for opening it by identity. It refuses anything that is not a volume GUID path, so a drive letter can never reach `create_usn_journal`. |
| `create_usn_journal(guid, serial, maximum, delta, proceed)` | One handle on `volume_device(guid)`: `GetDriveTypeW`, `GetVolumeInformationByHandleW`, `FSCTL_QUERY_USN_JOURNAL`, `FSCTL_CREATE_USN_JOURNAL` | Creating the journal of a fixed NTFS volume that has none. Everything is done on the one handle: the volume must be `DRIVE_FIXED`, NTFS, of the expected serial and not read-only, else `JournalCreation::Refused(why)`. It then queries the journal: active gives `Existing` (left untouched, since creating over a journal would change sizes other programs may rely on); an error other than 1179 gives `NotAbsent(code)`; on 1179 it asks the caller's `proceed` (a stop or a removal learnt meanwhile gives `Withdrawn`, with nothing done), then creates it (the control code works on a `GENERIC_READ` volume handle) and queries again, giving `Created(Ok(JournalSizes))` with the sizes NTFS gave, or `Created(Err(why))` when only the readback failed. The API has no create-only flag, so another program creating a journal between the query and the creation cannot be ruled out. |
| `file_reference_number(path)` | `GetFileInformationByHandle` on the path | A file's ID; used to check that a volume's root directory is still the one that was indexed. |
| `replay_usn_journal(path, &mut cursor)` | `FSCTL_READ_USN_JOURNAL` | One buffer of change records after the cursor, and the advanced cursor. Fails if the journal ID changed (the journal was deleted or recreated), which forces a rescan. |
| `path_from_file_reference(volume, id)` | `OpenFileById` + `GetFinalPathNameByHandleW` | Resolving a directory the in-memory tree does not know. |
| `FileIdReader::metadata(id)` | `OpenFileById` + `GetFileInformationByHandle` | The size, timestamps, attributes and link count of a file, from its own record. |

`replay_usn_journal` returns at most one 1 MiB buffer per call; callers call
again while the cursor keeps advancing. `FileIdReader::metadata` follows no
link, asks for no access to contents, and fails for a reparse point whose tag
cannot be read. `enumerate_ntfs_with_ids` returns each entry with its file ID
and its parent's, so journal records resolve back to seeded paths.

USN record and file layout parsing (`parse_records`, `parse_layout`)
bounds-checks every offset, and gives each name as its text
([names that are not Unicode](compass-core.md#names-that-are-not-unicode-nativers)),
so one that is not valid UTF-16 fails no buffer. A USN record's timestamp is
the time of the journal event, not a file time, and is never stored as one:
file times always come from the file's own metadata.

Some exports (`scan`, `enumerate_ntfs`, `enumerate_ntfs_with_ids`) are only
used by this crate's own tests. The service uses `scan_with_cancel`,
`scan_each`, `scan_each_with_refs`, `enumerate_volume`,
`enumerate_linked_names`, `FileIdReader`, the journal functions (including
`create_usn_journal`), `file_reference_number` and, on Linux, `lexical_absolute`,
`is_excluded`, `HeldRoot` and `subfolders`, by which its watches enter the same
folders as the walk, in the same way ([inotify](compass-service/inotify.md)). This crate
watches nothing: the service watches its roots itself (`WatchSet` in `watch.rs`,
[watched roots](compass-service/drives.md)).

Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
