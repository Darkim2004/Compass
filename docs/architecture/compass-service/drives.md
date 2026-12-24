# `compass-service`: drives, parked volumes and watched roots

**`drives.rs`** follows which volumes are mounted (issue #94), so that a
drive connected or removed while the service runs is indexed or left out
without a restart. The scanner polls every `DRIVE_POLL_INTERVAL` (5 s), and
volumes are told apart by identity, not by letter, since two can swap
letters between polls. `probe`
lists the eligible letters (`Eligible`: every fixed drive, or the drives of
the roots listed in `config.json`, of any kind) and what is on each
(`compass_windows::mount`): its `VolumeIdentity` (its volume GUID, its
serial, read with the root's file ID by one `GetFileInformationByHandle`,
the root ID, and the journal state), or nothing usable (the
root is not found, not ready, or holds no recognized file system), or
`unclear` (any other failure to open it, access denied or a volume locked
for a check; a fixed-drive letter whose type cannot be told,
`DRIVE_UNKNOWN`), which is no evidence and changes nothing. `DriveMonitor`
compares each probe with the last and says what changed, letter by letter
(`Change`):

- `Arrived`: a volume on a letter that had none;
- `Departed`: the letter's volume was missing from two probes in a row (one
  miss is not enough: a probe that fails as a whole, a zero
  `GetLogicalDrives`, says nothing and changes nothing);
- `Replaced`: another volume on the letter, by its fingerprint and root
  file ID (`same_volume`; NTFS gives every root the same ID, so the GUID and
  serial tell NTFS volumes apart, so a reformat while running is a
  replacement; a GUID that cannot be read this time says nothing, and the
  identity known stays, unconfirmed, until a probe reads both). Two volumes that swap
  letters between two probes keep the set of letters as it was, and each
  letter is replaced;
- `Remounted`: the same volume, but missing from the last probe, or with a
  journal known to differ (created, deleted, recreated; a query that failed
  is no evidence).

**Drives the service cannot read** (issue #228). A letter can stay unclear
for good: Google Drive mounts a fixed volume that only its user's session
may open, and BitLocker keeps a volume locked until someone unlocks it. That
is still no evidence of who is there, so the rules above do not change, but
it is worth saying. `DriveMonitor` keeps a second record per letter
(`unread`), apart from what it has seen there: a letter unclear in two polls
in a row is *unreadable* (`is_unreadable`), and stays so until a poll
confirms its volume or the letter is gone (a letter that never held a known
volume is gone after a second miss, like any other). A probe that fails as a
whole changes nothing. A letter whose type cannot be told (`kind_unknown`)
counts only if a volume was identified there before or it is already
unreadable, since it may be a drive that was never eligible. At the end of
each poll `follow_drives` hands the unreadable drives to the state
(`State::set_unreadable_drives`, `scan.drive_unreadable`), after the
departures and arrivals: the warning thus stands while a unit that left is
parked and its entries are still served. Known limits: a drive that opens but
whose known GUID can never be read again does not become unreadable (one
that already was stays so), and its unit waits for a probe; nor does a drive
of unknown type that was never identified.

**Drives outside what Compass indexes** (issue #228). A drive that Compass is
expected to index and cannot read is a gap: a warning, and an incomplete
index. A drive found automatically that is
*known* to be outside its scope is not (user decision 2026-12-22): it is
said once, as info, in `compass status`, and changes neither `complete` nor
an exit code. Google Drive's is the one known today. It must be recognised
positively, never from its letter, its file system or a refused open: a drive
nobody recognises keeps its warning.

The service cannot recognise it: LocalSystem is refused every open of that
volume, even one that asks for no access, and only an open volume tells which
drivers serve it. Impersonating the signed-in user would do, but a service
that opens volumes as its users is another security model. So the client
does, as the account it runs for:

- **The service offers.** `probe` reads the letter's device
  (`compass_windows::dos_device`) before the open and again after it was
  denied, and keeps it only if both agree (`opened`), so the device is the one
  that denied it. Any other failure, a locked volume or an identity that
  cannot be read once the volume is open, offers nothing. A later poll that
  does not see it so takes it back, though the warning stands.
  `State::unopened` (`state/unopened.rs`) puts such drives in each reply
  (`unopened`: their paths and devices, and `complete_without`, what
  `complete` would be without them), but only a drive that a client can take
  out exactly:
  - found automatically: a root listed in `config.json` was asked for;
  - none of whose entries was ever served (`State::served`, the units whose
    names or entries were published by a scan, a resume or a staged resume,
    until they depart). The record of a scan is no evidence: a first scan
    withheld because the drive could not be confirmed leaves one too;
  - with nothing else held against it than its own `scan.drive_unreadable`
    and its root's `watch.unavailable`, both in the bounded list of the
    reply.
- **The client recognises** (`known_drives.rs`: `settle_search` and
  `settle_status`, called by `compass`). It opens the device it was given,
  not the letter, which may have changed hands since, and only one of the form
  `\Device\Volume{GUID}` (`windows/known_drives.rs`). The volume is Google's
  when a registered file-system driver named `googledrivefs` and a version is
  in its path (`FileFsDriverPathInformation`) and none of Ntfs, ReFS, fastfat
  and exfat is. That is an allowance for the one mount checked on a real
  computer, not a proof about unknown drivers, and any other answer, an error
  included, is a no. The look runs on a thread of its own for at most 1 s
  for all the drives (`bounded.rs`); while one is stuck no other is started,
  and the reply stays as it was sent.
- What is recognised loses those two conditions, and `complete` becomes
  `complete_without` if every drive offered was recognised (one not offered
  already makes it false). A status gets `scan.drive_unsupported` instead, and
  the drive's row in `volumes` becomes `unsupported`, a state the service
  never sends.
  `unopened` never leaves the client.

Known limits: another account, or a program running as LocalSystem, cannot
open the volume either, so it still sees the warning and exit code 3; the
service's log keeps the warning.

`Attached` holds the monitor, what is eligible, and the units of listed
roots that wait for their drive (`missing`); `start` decides the first units
from a probe (when the drives cannot be listed at all, every listed root is
tried, as before, and the monitor takes their drives to be there,
`DriveMonitor::assumed`, until the probes learn who they are or that they
are gone; a letter unclear at start is taken to be there the same way, and
the first probe that identifies such a volume reports it `Remounted`, since
what was indexed there may have been another one), `leave` moves a unit out
and `join` moves the units on a drive in, grouping their roots again since
which are links could not be told while it was away, and `replaced` says
whether another volume is on a letter now than the probes saw there.

A volume is known everywhere by its **fingerprint** (`Fingerprint`, issue
#39): its volume GUID, which the Mount Manager keeps for the same partition
across reboots and reconnections, and its serial, which every format writes
anew. Neither alone is enough: a reformat may keep the GUID, and two volumes
may share a serial. The journal ID is not part of it, since a journal can be
deleted and created again on the same volume; it only says whether a replay
can carry on. A volume without a GUID (a SUBST drive) has none. One
comparison, `Fingerprint::verdict`, serves the polls (`same_volume`), the
start (`standing`), resumes and parked volumes: `Same`, or `Other` when the
GUID is read now and it or the serial differs; `Unknown` when the GUID
cannot be read, which says nothing either way (user decision, 2026-11-28).
GUIDs are kept in lower case. A unit's note saves the fingerprint of
the volume its entries were verified on (`State::fingerprint`: by a scan its
drive positively held, `Attached::fingerprint`, or by a resume that found it
on its letter), never whatever is on the letter now. An exact sector clone
put in a volume's place copies GUID, serial and journal, and cannot be told
apart from it.

**`parked.rs`** keeps the volumes that went away, for when they come back
(issue #94; user decisions 2026-11-26). A unit followed through its journal
that a start could resume (its note, `unit_notes`) is *parked* when its
drive leaves (`Persistence::park_unit`): what the store holds of it goes to
`%ProgramData%\Compass\parked\<letter>-<journal ID>.db` (`export_volume`,
written under a `.partial` name and renamed when whole), with its note and
the time it left, and then leaves `index.db`. Nothing of it stays in
memory. Anything else (a watched volume, one with something outstanding, a
failing store) is only dropped; a rename half read is in its checkpoint
and goes with it (#96). A file is found again by the fingerprint
in its note, on whatever letter the volume comes back (`find_volume`,
issue #39; two files of one fingerprint match nothing, and parking a volume
anew deletes what was parked of it before, once the new file is in place);
a file parked before fingerprints were kept only by its unit key and the
journal ID the volume has now (`find`). One gone for 30 days or more is not
found, and deleted. It goes back only when it can be resumed
(`parked_refusal`: its scope note, moved to the new letter when it comes
back on another (`scope_on`), is the one configured now; left resumable; the
journal still holding every record since; the same fingerprint, or the same
root ID for an older file). A refusal keeps the file: the journal and the
identity are read apart, so a refusal may come of a drive that changed in
between, and its age, the budget and the volume's next parking delete it
anyway. The configured roots and exclusions are never moved, so a volume resumes on
a new letter only when what is configured there is what was on its old one.
This holds at start as when the drive comes back while running, and never
while the store is failing; a file with a row of the wrong type is refused
before anything moves. The import replaces in one transaction whatever the
store holds under the unit's paths and of its key's names, so nothing of a
volume that had the letter meanwhile stays beside it; from another letter,
every key, path and volume name is moved to the new letter as it is copied
(`Store::import_volume_as`), and the note is written under the new key
(`scope_on` moves only the paths on the old volume; other paths and the
rest of the note stay). The
file is deleted only once the resume is accepted. A
failed import keeps the file and is not taken for a fault of `index.db`,
since it may be the file's; the unit is then scanned. A live resume marks the
unit replaying before its first entry is searchable, and a stop while its
entries load keeps the store's copy for the next start. One file per volume makes the
budget the files' real sizes, and deleting one gives its space back at
once, where rows deleted inside `index.db` would leave pages for SQLite to
reuse.

`expiry(volumes, now, max_age, budget)` decides, with the time given, which
to delete: those gone for 30 days or more (`MAX_AGE_SECS`; 29 days is kept,
30 is not), then the oldest departures until the rest fit in 500 MiB
(`BUDGET_BYTES`). A departure in the future (the clock was set back) counts
as now and is written so, so no clock change keeps a file for ever. Of two
departures at the same time the larger goes first. `prune`
applies it to the folder, and deletes anything there that is not a parked
volume (a `.partial` left by an interruption, an older schema); it runs at
start, after each park and at the 15-minute check.

What `list`, `prune` and `remove` log about a file is told once per file and
operation, not at each pass: the reason for a deletion (the expiry, or "not a
parked volume"), a deletion that fails, and a departure time that cannot be
corrected. A module-level `Reports` holds a mark per path and operation with
the text told; the same text is not told again, a different one is. A
deletion that succeeds or finds the file gone clears all of the path's marks,
a restamp that succeeds clears its own, and a complete listing of a folder
drops the marks of files no longer in it. A listing that failed, or lost an
entry to a read error, drops nothing.

**`watch.rs`: `WatchSet`** keeps a record per watched root, which outlives
its watches, and one `platform::TreeWatcher` per watch: `arm` watches a tree and
calls a handler with what changed and what that means for the watch (a
`Report`), and `close` ends it. On Windows it is a `notify` watcher (notify 9,
`windows/watcher.rs`), on Linux [a mark on the whole disk](fanotify.md) or
[a watch on every folder](inotify.md); what follows names notify where only Windows
is meant. What changed (`Changed`) is `paths`, read again with all that is below
them, and `folders`, whose own row alone is read again (none on Windows).

- Each watcher's callback forwards changed paths (except under the data
  directory, compared by path identity like everything else) as
  `WatchSignal::Changes`, carrying the watch's `Tag`: its root and a
  generation that is new each time the root is watched, so a signal from a
  watch since dropped (its drive removed, maybe another volume on the
  letter now; issue #94) is not taken for the current watch's
  (`current`). `rearm` drops a root's watch so the next `sync` arms a new
  one, for a volume that may have been away; what the old watch reported is
  dropped with it, since a scan of the unit follows.
- What a watch says of itself goes to its `Trouble` word, in one atomic
  step on the watcher's thread (issue #99): a count of the reports of lost
  changes (an event that `need_rescan`, or of kind `Other`: Windows'
  overflow) and a mark, kept by every later report, once the watch has
  ended (any watcher error, which notify 9 sends for a read that failed or
  could not be started again before it stops the watch; or the removal of
  the watched folder itself). With inotify an overflow ends the watch as well
  ([why](inotify.md#reading)). The callback never takes the state's lock.
- Some ways a watch stops seeing changes end no read and report nothing
  (issue #123): after a forced dismount the pending read never completes,
  even once the volume is mounted again, and a watch follows its folder when
  it is renamed or moved, not the name. So each watch holds, where one can be
  made, a *pin* (`removal::Pin`): a handle to the root, opened as the
  guard's, and the folder's final path by volume GUID, both taken just before
  notify's watch, so that a rename between the two shows. `verify` asks the pin for the path
  again: another path (by path identity) means the folder was renamed or
  moved; `ERROR_NOT_READY` or `ERROR_FILE_INVALID`, that its volume was
  dismounted; any other failure says nothing. Either finding is reported to
  the watch's `Trouble` as `Ended`, so what follows is the same as for any
  ended watch. The guard is kept: its registration survives a remount, and
  dropping it here could lose a removal it was being told of. The scanner
  verifies after each drive probe, and as a scan is published, before the
  state's write lock (`finish_scan`), so that a loss found then is published
  with the scan. Each check is a sample: a folder moved away and back between
  two leaves no trace. It compares one handle's name, not a file ID:
  `FileIdInfo` failed on the FAT32 and exFAT volumes tested. A root with no
  pin (a share, which has no volume GUID, or one that could not be opened or
  named) is not checked; verification asks a server nothing, though the
  scheduled walks still read a share. On Linux a pin is the root's device and
  inode ([a root renamed or replaced](inotify.md#a-root-renamed-or-replaced)), and
  the watcher itself is asked as well (`TreeWatcher::lost`): a mark goes when its
  disk is [unmounted and mounted again](fanotify.md#a-disk-mounted-again).
- The scanner takes the words in (`absorb`, in `take_in` after the drive
  probe, and at the start of every `sync`, before any watch is replaced):
  a root whose word moved is unsettled and gets `watch.events_lost`, at
  once, so the index is incomplete even while the scan waits for a probe;
  an ended watch is dropped, so the next sync arms another. A loss on a
  settled root is `pending`: its unit is walked once even with no watch
  left, and that scan's sync arms the new one; so is one on a root that was
  due anyway (watchable again), while one that waits after a failed
  recovery keeps waiting. Roots that leave the targets
  take their record with them (a drive gone, a journal following them now).
- `sync(targets)` watches and unwatches roots to match `targets`, and
  records `watch.unavailable` (a warning) for any root it cannot watch. A
  root that could not be watched, or lost changes, may have changed unseen,
  so arming its watch later does not clear its condition: only a walk does,
  made while one watch stayed whole and quiet throughout. `begin_walk`
  notes, after the sync before a scan's walk, every watch and its word as
  last taken in, and the records of the walked roots; the scan, as it is
  published, asks `Walk::disturbed` in the same write of the state, and
  every watched root, walked or kept, whose word moved since (before the
  walk or during it) gets `watch.events_lost` there, so no scan is
  published complete with a change lost. `sync_after` then settles the
  walked roots whose watch is still the one the walk began with and
  reported nothing since. A sync publishes what it took in before it arms
  any watch, which can take a while (a share).
- Recovery is bounded: `due(now)` lists the unsettled roots that are watched
  or `pending`, unless they wait. A walk that was to settle a root (it was
  pending, or unsettled and watched when the walk began) and did not leaves
  it waiting `RECOVERY_RETRY` (15 minutes, the periodic check's interval),
  its condition kept; a root's first loss during an unrelated walk is
  walked again at once. A watch that ended and is replaced keeps the wait;
  a root that could not be registered and can be now (issue #93) is walked
  at once. `Scanner::rebuild` scans again, at most as many times as there
  are roots, the units of the due roots, and `take_in` asks for them on
  every pass, held back like any scan (`hold_back`: not a unit that waits
  for a probe).
- Known limits (issue #123). notify 9.0.0 re-arms, reporting nothing, a
  read that fails with access denied on a folder that is there and not being
  deleted: what that read would have told waits for the periodic check. It
  ends silently a read cancelled by someone else: that watch stays dead,
  since a sync arms no root that has a watch, until its drive goes or the
  service restarts, and only the periodic check reads the folder again.
  Neither was ever produced but by fault injection, and a fix for both is
  proposed in
  [notify-rs/notify#1129](https://github.com/notify-rs/notify/pull/1129),
  still open. A watch on a share is not verified. A root that is a link
  retargeted keeps its pin on the folder it led to (see [links](indexing.md)).
  A swap of the folder and back while its watch is being armed can leave the
  two on different folders.
- `watch_targets` decides which roots need watching: all of them without the
  NTFS backend, otherwise only those of units no journal follows, so a root
  that is a link is watched whatever its drive has ([units](indexing.md)).
- A watched drive can be removed while it is watched (issue #104). A watch
  keeps its root's folder open, and Windows refuses to remove a volume with
  a handle open on it, so each root has a guard (`windows/removal.rs`, below) that
  releases the watch when the volume is about to be removed. A root whose
  guard was told so (`leaving`) is neither armed nor said to be unwatchable,
  is not `due`, and its unit is not read (see the scanner, below).
  `removal` says what a current guard was told, `renew` drops the guards of
  roots whose drive is known again, so the next sync makes new ones, and
  `rearm` drops a root's guard with its watch. `rewatch`, for a root whose
  name may lead elsewhere now ([links](indexing.md)), drops the watch alone: its
  drive did not change, and a guard dropped then would take with it what it was
  just told of a removal.
- A root's watcher and pin are in its `RootCell` (`root_cell.rs`), and a watch ends
  only through it (`retire`): an ended watch, `rearm`, `rewatch`, a root leaving
  the targets, a guard's release. The pair is closed on a closer thread of
  its own, the pin first, so that a watcher that never finishes closing
  strands no second handle (notify's `unwatch`, which returns once the
  folder's handle is closed; in place, if no thread can be started). No guard nor watch of the
  root is made while one is closing: a sync waits up to `CLOSE_GRACE`
  (1 s), once, then leaves the root `deferred`, unsettled, with
  `watch.unavailable`, and not `due` until it is armed. A walk made while
  it is deferred (its unit's scan asked for otherwise) tries to settle
  nothing, so it earns no wait, while a wait a recovery made under a watch
  earned is kept. The cell of a root that leaves the targets while its
  watch is closing is kept (`retiring`) and taken back if the root is
  watched again. When the close ends, the closer sends `WatchSignal::Idle`,
  and `take_in` syncs once `ready_deferred` says a deferred root can be
  armed: it is then due, and walked once. A root that then cannot be
  watched for another reason is refused like any other, and no longer
  deferred.

**`root_cell.rs` and `windows/removal.rs`: cells, pins and guards (issue #104).**
Each watched root's `RootCell`
holds, under one lock, its watcher and pin (`current`), whether one is being opened
or closed (`opening`, `closing`), the guard registered now (`epoch`) and what
that guard was told (`Phase`: `Active`, `Leaving`, `Gone`, `Stayed`). The cell is
portable; the guard is Windows' own, and outside Windows one that is never told
anything takes its place.

- A `Guard` is a device notification, `CM_Register_Notification` filtered on a
  handle to the root opened as notify opens it (following junctions), with
  no right to its contents. It is made only for a folder of its own drive's
  volume: the volume GUID of the opened handle
  (`GetFinalPathNameByHandleW`, `final_path`, which journal creation shares)
  is the letter's. A root that leads to
  another volume (a junction, a mounted folder) or to none (a share) is
  watched without, as before #104, and the log says so once (user decision,
  2026-12-01). The callback runs on a thread of the system's pool, the same
  in service and foreground mode.
- On a removal query, a removal pending or complete, the callback, for the
  current epoch only (a guard replaced since, or one that could not be
  unregistered, acts on nothing): marks the root `Leaving` (`Gone` on
  completion), reports the watch `Ended` ("its drive is being removed"),
  so the gap is known before anything waits, hands the watcher and pin to a
  closer thread, closes the guard's own handle (it would refuse the removal as
  well), waits until the root is neither opening nor closing a watch, at
  most `RELEASE_WAIT` (5 s, per callback: a volume with several watched
  roots may take that long for each; unbounded only if no closer thread can
  be started, when the watch is closed in place), and sends `WatchSignal::Removal(root,
  epoch)`. The bound is on the wait for the cell to become idle, not on
  taking its lock, which `verify` holds for one name query; a closer may go
  on after the wait gives up. It never vetoes the removal. A failed removal makes a `Leaving`
  root `Stayed`; a failure without a query of ours changes nothing.
- Arming takes three steps: under the lock, a root that is `Active` and has
  no watch, opening or closing, is marked opening; the `TreeWatcher` is armed
  without the lock; under the lock again, the watch becomes the root's
  watch if the root is still `Active`, and is otherwise handed to a closer
  in the same step that ends `opening`, so a removal's callback never finds
  the root idle while a late watch holds a handle. A watch that cannot be
  made releases its pin before `opening` ends.
- Dropping a guard unregisters it (from the scanner thread, never inside a
  callback), and leaves the root `Active` with no epoch. If unregistering
  fails, its handle is closed and its small context is kept for good, since
  a callback may still come; it acts on nothing.
- `open_alone` opens a path with no sharing at all, which fails while a handle
  with access to its contents is open on it, this process's watches included;
  the tests use it to prove a release closed the watch. A handle that only
  reads attributes, as a guard's and a pin do, does not stop it. It retries for up to 2 s on a
  sharing violation, since another process (an antivirus) may open a new
  folder for a moment, while a handle left open here stays open.
- Known limit: notify 9.0.0's `unwatch` returns `Ok` even when `CancelIo`
  fails, leaving the folder's handle open; the removal is then refused, as
  before #104.

The scanner's part (`scanner.rs`): a current `Removal` signal holds the root's
unit (`held`), says it is being indexed (`await_probe`) and asks for a drive
probe at once; `Gone` also marks it `removed`. While a root is leaving,
`hold_back` holds its unit's scan back, `readable` refuses to read its
unit's changes or unreadable paths, and a scan asks `Rebuild::admitted`
just before each unit's walk: a unit that is not admitted is not read, and
like an unconfirmed one (issue #94) it is withheld from the published
index and waits for a probe, while the store keeps it (`Persistence::keep`,
and `unloaded`), so a departure parks it from there. The probes then make the
unit depart (missed twice), or, once a probe positively finds its volume
after a failed removal (`Stayed`) or after a completed one (`removed`: a
volume back on its letter before any probe missed it),
`recover_removals` takes in what the released watches reported (so the
roots stay unsettled and say so), renews the guards, and holds the unit,
which this same poll releases to be scanned and watched again: whether or
not the removal's signal was taken in first, since the drive probe runs
before the signals are read. A read already in progress when the removal
is asked (a walk, a subtree read) can still refuse it; the removal works once
that read is done.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
