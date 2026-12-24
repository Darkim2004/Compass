# `compass-service`: indexing

**`units.rs`: `Unit`** is what is scanned, resumed and settled on its own
(issue #93): a volume and the roots on it (`units_of`, which groups the
roots by `volume_root`), or a single root that is not a folder of its drive's
volume: a share, or a root that is a link (below). Its key is the identity of
the volume's root, which is also the name the store knows a journaled volume
by, or of that single root (`Unit::is_drive` tells them apart). `unit_of`
finds the unit whose entry a path is: the innermost one holding it, since a
unit is not read below the root of another. `exclusions_of` gives the
exclusions that matter to a unit (inside its roots, or holding one, which
leaves it out altogether), and `own_exclusions` adds the roots of the units
nested in it (`nested_in`). `UnitScope` is a unit's own `Scope`, its roots
less those exclusions: scans, replay, watched changes and the retry of denied
paths all read a unit through it. `leaves_whole` tells whether a saved unit can
leave the index whole now that other units are what is indexed (issue #97):
it is none of them, and no volume of theirs lies under it or holds it (a
volume mounted in a folder of another, a share under another), so nothing of
theirs is under its key.

**Roots that are links** (issue #211, user decisions 2026-12-21). A listed
root that is a junction, a symbolic link or a mounted folder, or lies under
one (`through_a_link`), is a unit of its own, even when it leads to another
folder of the same volume. What is below it is not under its drive's journal
by that path: a record names the file by the folder that really holds it, and
the file IDs met there may be another volume's, which in the tree of the
drive would be taken for the drive's own files with the same IDs. So such a
unit is walked without file references, watched, walked again every
15 minutes and at each start, and never resumed or parked; the drive keeps its
journal and its restarts. A folder that is not there is no link, so a root
whose drive is away is grouped with it, and grouped again when it is back
(`Attached::join`).

- *Told by name.* The test reads the attributes of the root and of every
  folder above it. It is made at the start and when the drive comes back,
  not in between: a folder that becomes a link while the service runs keeps
  its unit until then. The walk has a check of its own for that
  ([the walker](../compass-windows.md#the-directory-walker)), so a file ID of
  another volume never reaches the tree meanwhile.
- *Nested in its drive.* When a root of the drive holds the link, the
  drive's own scope excludes it. The link's own row belongs to the link's
  unit too. Conditions and denied paths go to the innermost unit: reading a
  folder of the drive again settles nothing below the link.
- *Scanned together.* The scan of a unit that holds others includes them
  (`hold_back`), since what the index holds under its roots is replaced whole,
  and a unit waits for a probe when one nested in it must. A link is scanned
  alone beside its drive, which is left as it is.
- *What leads to it.* The drive's journal reports nothing below the link, but
  it does report what happens to the names above it. A removal in a delta that
  covers a unit nested in the one the delta was read for (`Delta::removed`) has
  taken its rows with it, so the nested unit is scanned again (`unsettled_by`,
  `scan_again`); no other unit is, the drive itself included. A directory
  record with a create, delete, rename or reparse-point reason, at or above a
  nested root, by its old path or its new one (`Delta::rebinds`), may also
  have left the watch on a folder that no longer has that name, so the watch is
  armed anew first (`WatchSet::rewatch`). The unit waits in `held`, indexing,
  for the probe that is asked for at once. The same goes for a share listed
  inside another.
- *Its scope is part of the drive's.* `scope_note` lists a drive's
  exclusions with the links nested in it, so listing or unlisting one has the
  drive scanned once at the next start.

**`scanner.rs`** is the single indexing worker thread (`compass-scanner`).
It holds `start_scanner`, the `Scanner` state, `scanner_loop`, the scope and
unit notes saved with the index (`scope_note`, `unit_notes`, `RESUME_FORMAT`)
and the small queries on the units. The rest is in children, as `impl Scanner`
blocks and their own types: `scanner/start.rs` (the start plan, `plan_start`
and its probes, `Scanner::resume`, `resume_unit`), `scanner/plan.rs` (`Plan`,
`rebuild`, `scan_plan`, `hold_back`, `due`), `scanner/watched.rs` (the
changes a watch reports, `take_in`, the retry of unreadable paths),
`scanner/drives.rs` (following the drive polls: `follow_drives`, `depart`,
`arrive`, `resume_parked`, the removal signals; not the crate's `drives.rs`, which
probes the drives) and `scanner/journals.rs` (draining the journals and what
becomes of one that fails), and `scanner/mounts.rs` (following the mounts on
Linux: [disks and mounts](mounts.md)). Its tests are in `scanner/tests.rs` (shared
fixtures) and `scanner/tests/` (`start`, `plan`, `watched`, `drives`, `mounts`,
`journals`, `links`, `removal` and `watch_loss`, by what each test exercises).
`start_scanner` probes the drives (`Attached::start`) for the units to
index, creates the `WatchSet`, watches the roots that will not have a
journal *before* the first scan (so nothing is missed during it), gives the
state the units and the missing roots' conditions, and spawns the worker.
The units and roots change from then on as drives come and go; this thread
alone changes them. The worker first decides which units the start
resumes (`plan_start`, [§4.1](../../ARCHITECTURE.md#41-startup)), loads what the cache holds of those alone
(`Persistence::load_into`), then carries on from the saved state on them
(`Scanner::resume`, `resume_unit`), and then runs
`scanner_loop`, whose first act is to scan the units that could not be
resumed (everything when none could). Each iteration of the loop, every
200 ms or sooner (at once while a journal has more to give than one poll
reads):

1. stops if the stop flag is set;
2. collects `ScanTrigger::Full` (a rebuild request: every unit);
3. every 5 s, probes the drives (`Scanner::follow_drives`, `drives.rs`), then on
   Linux the mount table (`follow_mounts`, [disks and mounts](mounts.md)). A
   departed unit leaves at once (`Scanner::depart`): its journal and watch
   are dropped, the store parks it when a start could resume it
   (`parked.rs`) and forgets it in one write either way
   (`Persistence::forget_unit`, `Store::forget_volume`: its entries and
   denied paths under its roots, its volume's names and position, its
   note), then `State::depart` takes it out of the live index. Nothing
   about it is outstanding afterwards, so it costs no scan. Every departure
   is taken in before any arrival (issue #39), so a volume that moved to
   another letter, or two that swapped letters, are parked before their
   arrivals look for them; an arrival of a volume still known on a letter
   the last probe missed waits for the next probe (`waiting_arrivals`). An
   arrived unit (`arrive`) is added to the units and roots, and resumed from
   where it was parked when it can be (`resume_parked`: the parked file of
   its fingerprint, from any letter, that `parked_refusal` accepts, read
   back only while its letter still holds it): the parked rows go back into
   the store, the entries into the live index 4,096 at a time, the names
   into its tree (`load_tree`, under the unit's own key), the unit counts as
   scanned with its denied paths (`State::resume_unit`) and, once its
   letter is checked again to hold the same volume, its journal is
   replayed. Its entries are staged from the first one (hidden from
   search) and served, with the parked file deleted, only when its own
   journal has caught up and the letter is checked once more
   (`reveal_staged`); a volume that changed at any of these checks leaves
   the index unserved, and its parked file stays to resume from.
   Otherwise the unit is scanned on its own, and the parked file is kept;
   a replaced one departs and arrives. The links on a drive (above) leave,
   arrive and are remounted with it, links first when they leave. A remounted unit keeps its journal
   when the journal still holds every record since its position
   (`VolumeJournal::continued_by`); otherwise, and always for a watched
   one, whose watch is armed anew first (`WatchSet::rearm`), it is scanned.
   A root that could not be watched and is watched now that a departure
   leaves less to watch is walked again once due, as after a scan. The units that
   wait in `held` (below) are to be scanned once a probe positively finds
   their volume on its letter (`Attached::confirms`: there, not missed,
   its identity read in full, by this probe); a letter that cannot be
   read, a GUID that cannot, or drives that cannot be listed at all, is no
   evidence, and they wait on, so a drive that cannot be told about is not
   scanned again and again. A share is on no letter, so no probe tells about
   it, and it is taken to be there. A departed or replaced one is taken out of
   them first: the volume that comes on its letter may be resumed.
   It then checks that every watch is still where it was armed
   (`WatchSet::verify`, [drives](drives.md)), collects watcher paths and takes
   in what the watches reported of themselves (`WatchSet::absorb`), asking a scan of the units whose
   unsettled roots are due (`WatchSet::due`), after the probe so that what
   a watch the probe dropped reported is ignored (`WatchSet::current`, and
   the record of a root that left goes with it): a removed volume's watch
   must not have the volume just resumed on its letter rebuilt
   (`Scanner::take_in`). Watcher paths and
   scans asked only for units that left are dropped. With every listed
   root on a missing drive, a scan has no root to read and that is no gap
   of its own (`Rebuild::missing_roots`: no `scan.no_roots`);
4. every 15 minutes, adds what is due (`Scanner::due`, [§4.3](../../ARCHITECTURE.md#43-live-updates)): the units that neither a
   journal nor [a mark on their disk](fanotify.md#no-walk-every-15-minutes) follows, and
   those with something outstanding. It also reads
   again the paths denied to the service whose retry is due
   (`retry_unreadable`, [§4.3](../../ARCHITECTURE.md#43-live-updates)), except on units about to be scanned;
5. **scans** what was asked for (a `Plan`: every unit, or some) with
   `Scanner::rebuild`, except (`hold_back`) the units whose drive the last
   probe missed, or that wait in `held` already: they wait in `held` for
   the probes, which either confirm the drive gone, and the unit leaves
   unscanned, or find it, and it is scanned then. Scanning it before would
   fail on a drive that may only be going away, with `scan.failed` and its
   saved state lost. No scan waits for a unit that may still be parked
   from the store: what the store holds of one is *kept*
   (`Persistence::keep`, issue #39), and every save of the whole index, a
   scan's or the retry after a failed write, leaves its entries, recovery
   paths, journal position, names and note as they are, and writes nothing
   the live index holds under its roots (`Store::save_index_keeping`; a
   folder of it where another unit's volume is mounted is saved as usual).
   It stays kept, however long the probes take, until it is parked or
   forgotten when it departs, a scan of it that ends with its drive
   confirmed is published (`seed`, `Persistence::release`), or a journal
   follows it again (resumed from where it was parked). The
   journals of the units scanned are dropped first,
   because they refer to the index being replaced; the others are kept, and
   follow their volumes in the new index. Watcher changes on the units
   scanned are dropped, the others' are still applied;
6. **drains the USN journals** every 2 s, one volume at a time (up to 64
   buffers per volume and poll, committing each with the position its volume
   reached). A batch's records are the volume's own, but the paths they name
   are read through its letter, so after a batch that read anything the
   letter is checked to still hold the volume, positively (`Attached::holds`:
   mounted now, and the same volume by its own identity; a GUID that
   cannot be read now is no match, since every NTFS root has the same file
   ID; a root on no drive letter, a network share, is not followed by the
   probes and holds): if it is gone, unreadable or another
   volume, the batch is not committed (a file it took for removed may only
   have been out of reach), and since the journal went past it, the journal
   is dropped, the drives are probed at once and the unit waits in `held`,
   being indexed meanwhile (`State::await_probe`; `batch_unconfirmed`). The
   store still holds the unit as of its last committed batch (with the
   renames under way there, #96), kept as it is meanwhile, so if the probes
   confirm the
   drive gone, that is parked when the store's note still says a start
   could carry on from it and nothing is due on it live. For
   the same reason a scanned unit whose drive does not hold the same volume
   when the scan ends is not published (`Rebuild::confirmed`,
   `seed::withhold`): its records, names and journal are taken out of the
   new index before it is saved, it is saved as not resumable, and it is
   indexing, in `held`, until a probe positively finds its volume, and it
   is scanned again, or confirms it gone. A journal
   read error on a volume whose root cannot be opened any more, or whose
   letter holds another volume now, is a drive going away or two swapping
   letters, not a broken journal (`Scanner::journal_unreachable`): that
   journal is held (`unreachable_journals`, not read; the replay is not over while one
   is) and the drives are probed at once, which confirms the departure or
   replacement or, once a probe positively finds the volume on its letter
   (a letter that cannot be read says nothing), reads the journal again. Any
   other read error
   means that volume's cursor is no longer valid: the volume alone is
   scanned again with that reason, the others keep what they read and are
   read on in the same poll (a journal that keeps failing does not keep a
   healthy one from catching up; issue #39), and a
   `journal.read_failed` error (key `journal-read:<unit>`) is shown while
   the scan runs; finishing it clears it. That scan is held back as any
   other (`rescan_failed`, `hold_back`), keeping its reason for when it
   runs;
7. applies **watcher changes** as an incremental scan, unit by unit
   (`apply_watched`): deduplicate to the topmost changed paths, remove
   each, and re-walk it (or just remove it if it no longer exists). Only
   while the unit is readable (`Scanner::readable`: not in `held`, not
   missed by the last probe, and its letter positively holding its
   volume) before and after the read; otherwise its changes are dropped
   and it waits in `held`, being indexed meanwhile (`State::await_probe`),
   to be scanned once a probe finds it. A watched
   drive going away would have its paths read as removed, and one holding
   another volume now would have that volume's read in;
8. retries a dirty store.

**What `Scanner` keeps between iterations.** Sets are of unit keys (the
volume's identity, as for `Unit`); this thread alone reads and writes them.
`coverage` is the roots (they follow the units as drives come and go), the
exclusions and the stop flag, handed out as a `Scope`.

- `held`: units not to be read or scanned until a probe positively finds
  their volume on its letter (`Attached::confirms`): their drive was missed,
  changed while they were read, is being removed, or a batch or a staged
  entry set could not be confirmed; or what leads to their root changed
  (`scan_again`). They are indexing meanwhile
  (`State::await_probe`), unless the service cannot read their drive
  ([drives](drives.md)), and leave when a probe confirms the drive gone.
- `unreachable_journals`: volume keys whose journal could not be read
  because its drive seems gone or another volume is on the letter
  (`journal_unreachable`). Not read, and the replay is not over while one
  is; a probe that positively finds the volume clears it. One on a drive the
  service cannot read does not hold the replay open, nor does a staged unit
  there (`settle_replay`, `can_replay`); the replay is reported again when
  such a staged unit can be read.
- `being_removed`: units whose root guard reported the drive removed
  (`Phase::Gone`, issue #104), watched again once a later probe positively
  finds their volume (`recover_removals`) unless they departed first. A unit
  whose removal is only pending or has failed (`Leaving`, `Stayed`) is in
  `held` alone.
- `unloaded`: units indexed now whose saved state the store keeps
  (`Persistence::keep`) but of which nothing is live: a start was to resume
  them and their letter no longer held their volume, or it could neither
  tell nor park them. What the store holds is what the last run saved,
  whatever the live state says is due, so a departure parks from that
  (`depart`).
- `unverified`: units parked at start because who was on their letter
  could not be told (`StartPlan::unverified`), with the deadline
  `UNVERIFIED_PATIENCE` after which they are scanned anyway.
- `undecided`: saved units not indexed now that the start could neither
  tell nor park, kept in the store until a probe tells who is on their
  letter (`settle_undecided`).
- `staged`: units resumed from saved or parked state whose entries are in
  the index but hidden, each with what the later check needs (`Staged`: the
  fingerprint it was saved or parked as, the root ID for a note saved before
  fingerprints were kept, and the parked file to delete once served).
  `caught_up` is the units whose journals the last `drain_journals` read to
  their end, none failed or unreachable; `reveal_staged` serves a staged unit
  among them once its letter is checked again.
- `waiting_arrivals`: drive roots where a volume arrived that is still
  known on a letter the last probe missed (`left_unsettled`), taken in at
  the next probe.
- `parked_unit_resumed`: a volume was resumed from where it was parked since
  the loop last looked, so its journal is read at once.
- `held_back_reasons`: why the scans `hold_back` postponed were asked for (a
  journal that could not be read), reported with the scan that runs them.
- `next_drive_poll`: when the drives are next probed; set to now wherever a
  probe is wanted at once.
- `unreadable`: `UnreadableRetry`, the next retry of each denied path by
  identity key (`next_retry`): an hour after the path is first seen
  (`UNREADABLE_FIRST_RETRY`), then daily; a path no longer unreadable is
  forgotten.

A `Plan` is `All` or `Units(keys)`; an empty `Units` is still a rebuild,
one that leaves out what belongs to no unit, and only a plan whose units
all left is dropped. `StartPlan` is `plan_start`'s decision: `resuming`
(units whose cached entries are published), `fingerprints` (who each is,
verified on its letter), `unverified`, `changed` (resumed units whose
letter no longer held their volume once their entries were read, set after
`load_into`) and `unparked` (parked files read back into the store, deleted
once the unit is resumed). `Standing` is where a saved unit stands from what
its letter holds now: `Here`, `Replaced`, `Gone` or `Unknown`.

`scope_note` is what a start compares to resume a unit: the format number
`RESUME_FORMAT`, the backend, and the unit's roots and its exclusions
(`own_exclusions`) by identity. Raise `RESUME_FORMAT` when a change to indexing makes a saved
index unfit to resume from: 2 stopped replay indexing NTFS's own files under
`$Extend` (issue #1), which a saved index may still hold; 3 keeps what a
saved index says about itself by volume (issue #93); 4 stopped replay dropping
names that end in a dot or a space, or reading another file for them (issue
#212), which a saved index may lack or hold wrong. `unit_notes` marks a
unit resumable when NTFS is enabled, one of the journals follows it with no
rename half read, and nothing is outstanding on it (`State::due`).

**`seed.rs`** performs the scans ([§4.2](../../ARCHITECTURE.md#42-full-scans)). `scan_units` takes a `Rebuild`: the
units to scan, the units to keep as they are with their journals, notes and
recovery state. It logs `<scan> started: <reason>`, the reason in full even
when it repeats a condition just logged, such as `journal.read_failed` or
`watch.events_lost` (user decision 2026-12-13, issue #166): the line says
why this scan runs. It marks the scan in progress and builds a `Seed` (the new
index itself, as an `IndexCell` that the volumes' trees are in from the
start, plus each scanned unit's outcome, the journals and the denied
paths). With units to keep (`keep`), the seed starts from their records,
copied from the live index, and from their file names, which each kept
journal copies into it (`VolumeJournal::moved_to`, `VolumeTree::copy_into`);
nothing about them is read from the disk, and they are not replayed while
the scan runs, so their positions still describe what was copied. The units
to scan go through `seed_ntfs` (each volume from its MFT, or walked when it
has no journal and none can be created, `journal_creation.rs` below) or a
plain walk. The seed is persisted straight from the
index together with the journal positions (`publish_seed`, which holds the
index for reading while `Persistence::replace_all` runs) and swapped in with
`finish_full_scan`. With nothing to keep it is a full scan (`whole`). Walk
results go directly into the seed's index; there is no intermediate map of
every record. What belongs to no unit any more (a volume no longer indexed)
is neither kept nor scanned, so it is gone from the index and from the
store. What is staged of a kept unit (issue #39) stays hidden in the seed's
index; a scanned unit is served as the scan reads it.

A scan of some units runs **alone**, without copying the others (issues #103
and #143), when at least one unit is scanned and one kept; every root is a
drive letter followed by plain components (no `\\?\`, UNC, `.` or `..`,
whose identity keys would not match the paths the scan indexes); no kept root
is inside a scanned one, and no scanned one inside another (`stands_apart`:
what is under a scanned root is replaced, so a link can be scanned alone
beside its drive, not the drive beside its link); and the store can take
the scanned volumes alone (`Persistence::admits_scanned`, decided before the
scan). A volume the index knows names of is also measured first
(`names_fit`): a rescan forgets about as many names as it installs, so twice
the old count must fit `APPEND_LIMIT` (200,000). A larger one, such as `C:`
when its journal is lost, goes the copying way from the start rather than
scanning into an index of its own and then copying. The check cannot see a
volume whose last scan had no journal, since no names of it are known: a large
one is scanned alone and then copied, about 1 s slower on 520,000 entries
([BENCHMARKS.md](../../BENCHMARKS.md#a-volume-rescanned-without-copying-the-others-2026-12-13)),
as happens to `C:` when its journal is deleted and it is first scanned before
the deletion ends. Alone, nothing is kept in the seed: the scan goes into an
empty index and the kept journals stay where they are.

Before the drives are confirmed, `prepare_alone` collects the scan's file
names (`VolumeJournal::export`) and works out, under the live index's read
lock, what differs from it for each scanned unit (`changes`): the records
the scan has that the index lacks or holds otherwise (`record`), and the
paths the index holds under the unit's roots that the scan does not
(`records_under`, `contains_path`). The live records under a unit's roots are
that unit's alone, since no other unit's root is under them (`stands_apart`)
and roots do not change while a unit exists (a changed scope is read at start,
when nothing of the unit is served). No live record belongs to no unit either, since a departure
removes its own; applying in place would leave such a record, which only a
copy or a full scan drops. Nothing but the scanner thread writes the live
index, and it is busy with this scan, so the difference still holds when it
is applied. A volume the index holds nothing of is the case where everything
differs.

When what differs, the new names and the old ones are at most `APPEND_LIMIT`
in all (a hard-linked file counts once per new name, and once among the old
ones), they are applied to the live index in place. Otherwise a copy of the
kept units is built as `keep` builds it, outside the locks, and the whole
scan added to it. Every step until then asks the stop flag between records
(the pass that marks what lies under a unit's roots, over the whole live
index and outside the write lock, is not interrupted). The confirmation
then withholds what it withholds from the scan, as for any scan, and
`publish_alone` saves the scanned volumes alone (`Persistence::save_scanned`)
and publishes: the copy as usual, or the changes under the state's write lock
and then the index's as the scan is published (`apply_changes`), with nothing
read from the disk. For each scanned unit it forgets the volume's old names,
then removes and adds what differs and installs the new names; a unit the
confirmation withheld is instead removed whole (`delete_subtree`), so nothing
read through a letter that was not confirmed is published. That removal is
not bounded by `APPEND_LIMIT`: it costs what the unit's departure costs
(`State::depart`), which a drive that cannot be confirmed usually is about to
have. Either way what was staged of the unit is served again.

Applying the difference leaves an unchanged record where it was, while a copy
puts the kept units first: index order (`--no-rank`, and ties in a ranked
search) therefore depends on which way a scan went. In return, a volume found
unchanged, the usual case at the 15-minute check, adds no garbage for
`maybe_compact`. A stop is asked once more before the save, and not after it:
what the store holds is then published. A save that fails is a failed write
like any other: the scan is published and `retry_snapshot` saves the whole
index from the live one, at once when the store refused the partial save or
was faulty.

An NTFS volume (`seed_ntfs_unit`) goes in two passes. The MFT enumeration is
noted in the index as files known by ID, with a name-only record for each
in-scope path (`index_snapshot`). In a full scan that early index is
published at once (`publish_partial_volume`: a new index of the other
results plus the volume's names, built without the lock and swapped in; only
the scanner thread modifies the index, so the snapshot taken is still
current), so a large volume is searchable while its metadata is read. A scan
of some units serves the index as it was until it is done, since it has to
hold the others. Then `seed_volume` walks the roots. The walk is
authoritative for what it reaches and indexes each entry with its file ID,
so the tree knows every name of a file with hard links, not only the one the
enumeration reported. A name it did not reach (outside the roots, excluded,
in a folder it cannot list) is taken over from the early index
(`VolumeTree::adopt_names`), so journal records about it can still be
placed; the ones inside the roots keep their MFT record and get their
metadata read one by one.

The other names of files with several (`enumerate_linked_names`) are read on
a thread beside the walk, not beside the enumeration: two passes over the
MFT slow each other down and the names would be searchable later. Those
files are then read by ID (`refresh_linked_files`) and every indexed name of
each gets the file's own metadata. A directory listing reports the
directory's own copy of the size and timestamps, and NTFS refreshes only the
copy in the directory the file was opened through, so a file changed through
one name lists stale values under its others, the enumerated name included
(issue #37). Reading by ID costs one open per file rather than one per name;
almost all of these are system files with a second name in the component
store, about a tenth of a Windows installation. Names the walk did not index
are left alone (out of scope), and a file gone since it was listed or not
readable keeps its listed values. A failure to read the other names is
logged, not reported: the scan is then what it was before they were read.

What a scan reports, and at which severity (the codes are in [§5.1](../../ARCHITECTURE.md#51-conditions)):

- **Portable walk.** A folder or file it cannot read is a warning,
  `scan.access_denied` or `scan.failed`. Access denied with a path goes to
  the seed's `unreadable` (recovery state: results stay incomplete, but it is
  not a reason to scan again); any other warning makes the scan incomplete
  and due again ([§4.3](../../ARCHITECTURE.md#43-live-updates)). Names skipped for not being Unicode are
  `scan.non_unicode` (info); `scan.no_roots` (warning) when no root is
  configured or available.
- **NTFS metadata walk.** A folder it cannot list is *info*: the names the
  MFT enumeration found in it are then read one by one, so the folder is not
  a gap by itself. A name whose metadata cannot be read is the gap. A file
  denied access is saved as the path to read again: the deepest folder the
  walk could not list that holds the file (`unreadable_subtrees`, which is
  what a retry rescans), or the file itself when no such folder does. An
  unlisted folder that holds no denied file stays info. Any other failure is
  one `scan.failed` warning with the number of names, and makes the scan
  incomplete. A metadata walk that fails as a whole is `scan.failed` as info,
  for the same reason.
- **Journal created.** A journal the service created for a unit during its
  scan (`journal_creation.rs`) is `scan.journal_created`, info, with the
  volume as its path and the sizes NTFS gave in the message. It is one of
  the unit's scan conditions: shown until that volume's next scan, not after
  a restart that resumes it.
- **No journal.** A volume or root that is scanned and followed without its
  change journal (USN unavailable, or the NTFS seed failed and the walk was
  used) is `scan.journal_unavailable`, info: its results are right and the
  watcher keeps them fresh. When no journal was created for a volume that
  has none, the message ends `; no journal was created: <why>`.
- **Progress.** While a full scan has published the names and their metadata is not
  read yet, `index.metadata_pending` (info).

The scan's summary line ends in `coverage complete` or `coverage incomplete`,
or `coverage complete but for paths denied to the service` when the only gaps
are the `unreadable` ones. A scanned unit is saved as resumable (`UnitNote::resumable`) when
the scan left nothing out on it but those paths and it is followed through a
journal.

**`journal_creation.rs`: `make_journal`** creates the change journal of an
NTFS volume that has none (issue #95; user decisions 2026-11-25 and
2026-12-04). `seed_ntfs_unit` calls it, through `Rebuild::journal_maker`,
when the ordinary `query_usn_cursor` of a unit being scanned fails with
exactly `ERROR_JOURNAL_NOT_ACTIVE` (`journal_not_active`); a journal being
deleted (1178), access denied or any other failure is not a missing
journal, and the unit is walked and watched. It acts only when all of these
hold, and otherwise says why not:

- `create_journals` is on ([host lifecycle](host.md)).
- The drive polls identified the volume on the unit's letter with a GUID
  (`Attached::fingerprint`), and the letter positively holds that same volume
  now (fingerprint verdict `Same`).
- At least one of the unit's roots is in scope (the unit is not wholly
  excluded).
- Every root of the unit, opened as the walk and the watcher open it
  (following junctions; `final_path` in `windows/removal.rs`, with
  `VOLUME_NAME_GUID`), is that volume's own folder at the root's own path.
  A root that leads elsewhere keeps the whole unit walked and watched: a
  journal of this volume would record the changes under the folder the root
  leads to, not under the root. A root that is a link is a unit of its own
  (above) and is not among them, so it does not stop its drive's journal from
  being created (user decision 2026-12-21); this check catches a folder that
  became a link after the units were told apart.
- `compass_windows::create_usn_journal` does not refuse the volume ([the NTFS backend](../compass-windows.md#the-ntfs-backend)):
  fixed, NTFS, the expected serial, not read-only. A journal that already
  exists is left as it is.

It asks for a 32 MiB maximum and an 8 MiB allocation delta (`JOURNAL_MAXIMUM`,
`JOURNAL_DELTA`; the typical settings Everything's documentation gives).
Measured on the test VM (BENCHMARKS.md), that request got what a request of
0 gets: 1 MiB with a 256 KiB delta on 300 MB, 2 MiB / 512 KiB on 4 GB,
4 MiB / 1 MiB on 12 GB, 32 MiB / 8 MiB on 64 GB, 256 GB and 1 TB; the other
requests measured on 4 GB were kept (16, 33 and 128 MiB), 31 MiB / 8 MiB
giving 31 MiB / 7.75 MiB. The sizes obtained are reported, not corrected
(user decision 2026-12-04). A created journal is `scan.journal_created` in
the unit's conditions, saying what was created; whether the volume is then
followed through it is the scan's to say (a cursor query or an enumeration
that fails still falls back to the walk, with `scan.journal_unavailable`);
a journal deleted before its sizes were read back is still reported as
created, saying why they are not known. The creation is logged when it is made, not when the scan publishes, since
a stopped or withheld scan publishes nothing and the next run cannot tell
who made the journal; the scan's log of its conditions leaves it out. A
journal found active when it was to be created (another program made it
meanwhile) is logged and used. When none is created, the
`scan.journal_unavailable` message says why. The scan asks again whether
the unit may still be read (`Rebuild::admitted`, and the stop flag) after
the checks, and `create_usn_journal` asks once more after its own query of
the volume, just before the creation; a refusal is checked the same way
before the walk that replaces the journal, since a root probe that failed
may have failed because the drive is going. A removal (issue #104) or a
stop that came meanwhile wins: nothing is created, and the unit is not read
(`Made::Withdrawn`), like one not admitted at its turn. A change already
asked of NTFS when the removal comes is not undone.

The ordinary query then runs again and the cursor is taken from the new
journal before the MFT enumeration, as for any journaled volume. The watch
the unit had is dropped when the scan is published (`watch_targets` follows
the journals), and the unit's note is resumable, so the next start resumes
the volume from its journal instead of scanning it. A journal deleted while
the service runs (`fsutil usn deletejournal`) fails the replay, that volume
is scanned, and the scan creates a new one (user decision 2026-12-04); if
the scan comes while the deletion is still in progress (1178), the volume
is walked and watched until its next scan, which creates it. Nothing is
created for a removable drive (even NTFS), a read-only volume, exFAT or FAT,
a network share, a volume without a GUID (a `SUBST` drive), a unit whose
letter changed hands, or a wholly excluded unit. The foreground host reads
no journals and creates none.

**`volume.rs`: `VolumeTree`** is one NTFS volume's view of the files the
search index knows by ID ([the search index](../compass-core.md#searchindex-indexrs-postingsrs)), with the Windows side of it. It used to be a
namespace of its own, `file reference number → (parent ID, name)`, with its
own copy of every file name on the volume, next to the index's copy of the
names of the indexed ones. Now the names live only in the index, and the tree
is a small handle: the index cell, the `VolumeId`, the volume's root path and
ID, and the set of files whose names changed since the last save
(`track_changes`, `take_changes`, `has_changes`; a scan builds the tree
without tracking, because it is then saved whole). Its methods (`insert`,
`remove`, `links`, `add_link`, `remove_link`, `link_path`, `resolve`,
`known_path`, ...) keep their meaning, and each takes the index lock for
itself, briefly. Reading the file system happens between calls, never under
the lock, so searches go on during replay.

- Paths are not stored; they are derived by walking parents up to the root
  (`known_path`, through `SearchIndex::file_path`). Renaming a directory is
  one `set_name`, and every descendant's derived path, and every record
  below it, follows automatically.
- A file with hard links has several names (`Link`s): one node per name in the
  index, linked in a ring. `add_link`, `remove_link` (which promotes another
  name when the first goes) and `link_path` manage them. Directories always
  have exactly one name (`insert`). MFT enumeration reports one name per file;
  the others are learned from the metadata walk, which inserts each entry
  with its file ID (`index_walked`, which reports a second name), from the
  volume's file layout (`adopt_links`, for names the walk does not reach),
  and from journal records after that. A change of a file's names, including the loss
  of a name to another file that differs from it only in case ([the search index](../compass-core.md#searchindex-indexrs-postingsrs)), marks
  the file as changed.
- `index_snapshot` (a free function; it replaced `from_snapshot_into`) notes
  every name an MFT snapshot reports in an index, as a file known by ID, and
  then, for the early publish, indexes a name-only record for each in-scope
  path. It memoizes directory paths (most records share theirs with many
  others), skips records under non-Unicode names (counting them), and leaves
  out orphans and cycles, which have no path. The records carry no metadata
  (`None`): USN timestamps describe journal events, not file times, and the
  metadata is read separately. Of names that differ only in case, the record
  read last keeps the name; the displaced files are not tracked, since a scan
  saves the tree whole.
- `index_walked(entry, file)` indexes an entry the full scan's walk found,
  with its file ID where the file system gave one. `adopt_names` then takes
  from the early index the names the walk did not reach and the new index
  lacks, and returns the files that thereby have several names.
  `adopt_links` does the same with the names `enumerate_linked_names`
  reports, for files the tree already knows (NTFS's own files, which the
  enumeration leaves out, are left alone). `clear_records` drops the
  records under a directory that moved out of scope, keeping the files
  known. `in_index` makes a tree in an index and
  adopts what the index already knows of the volume; `restore` rebuilds a
  saved tree in an index that already holds the saved records (it collects
  the saved names, then adds them with `add_names`, because a name can only
  be placed once its directory is and they are saved in ID order, not
  parents first: the names find the nodes of the records' paths, and only
  files without a record need nodes of their own; `load` returns false if it
  was interrupted, and no tree results); `copy_into` makes the same tree in
  another index that already holds the records of the volume's indexed
  paths, for a scan of other volumes that keeps this one without reading it
  again: it collects the names asking the stop flag every 4,096 of them,
  places them as one uninterruptible step, and the copy goes on tracking the
  changes not yet saved. It is `export` (the names collected, without a
  lock on the destination) followed by `install` (placed in an index the
  caller has locked), which a fresh scan uses to add its volumes to the live
  index under the lock it already holds. `names_in` hands every name to the store, in
  increasing file ID (as a signed integer) with a file's names together,
  first known first.
- `resolve` falls back to `path_from_file_reference` for an unknown ancestor
  (for example, a system directory missing from the enumeration) and notes
  its path in the index (`place_file`), which also places whatever was
  waiting under it.
- Files stay known until a delete record arrives, even if their metadata
  cannot be read or they lie outside what is indexed, so later records
  beneath short-lived or renamed directories still resolve.

**`journal.rs`: `VolumeJournal`** is one volume's cursor, tree, the sets of
IDs that could not be placed (`unresolved`) or were skipped for their names
(`non_unicode`), and the name each in-progress rename started from
(`renaming`). `replay_journal` reads one buffer of a volume, so that each
volume's delta is committed with its own position: a read that fails leaves
the journal as it was, with nothing of the buffer applied and every other
volume's progress saved, and only that volume is scanned again.
`apply_usn_change` translates each record. Records are processed some time
after they were written, so a file may already be gone or renamed; that is
normal, and later records describe it:

- the *old-name* half of a rename is remembered in `renaming`; the
  *new-name* half carries the destination, and until it arrives the tree
  keeps the source path. The two can be read in different buffers, and
  `renaming` is saved with the position, so a restart between them still
  knows the old name (issue #96);
- a *delete* (the file's last name is gone) removes every known name and the
  record's own name from the index, and forgets the node;
- a **directory** record has exactly one name, so (`apply_directory_change`)
  it replaces the node's name and resolves its path. Where the directory was
  before comes from the rename's own old-name record when there is one (the
  old parent's path plus the old name), otherwise from the tree. The old
  path must never be looked up by the directory's own ID: the file system
  would answer with the path it has *now*, and the move would go unnoticed.
  That is how a directory the tree cannot place (its parent is known only to
  the file system, or it was created and renamed before the enumeration saw
  it) is still moved correctly:
  - *unresolved*: count it and remove its previous path if there was one.
    When such a directory was moved under a parent that nothing can place (or
    given a name that is not Unicode, which is noted in `non_unicode`
    instead), the index has dropped the records below it at once, because no
    path leads to them;
  - *moved* (the path changed, including a case-only rename): remove the old
    path, re-walk the destination, and list the directory in the delta's
    `moved` set. By then the index has already moved the directory's node and
    its records with it, so the records sit at the destination, stale; they
    are dropped when the delta is applied, just before the rescan's upserts
    index the directory afresh ([index state](state.md));
  - *renamed from an unknown origin* (only the new-name record was seen and
    the tree did not know the directory): there is no old path to remove,
    but the destination is still walked, once, so its contents are indexed.
    If the old-name record names a parent that nothing can place, the
    record is counted as unresolved, since the old path may still be indexed;
  - *out of scope*: never stat it. If it moved there from elsewhere, the
    records that came along with it are dropped at once
    (`VolumeTree::clear_records`), since nothing is indexed where it is now;
  - otherwise stat it and upsert the entry. If it is gone it is removed; any
    other error is recorded as a path issue. A directory the service was
    denied (`State::unreadable_paths`, handed to `replay_journal`) is also
    walked again in full: a permission change is such a record, and the
    directory's own metadata says nothing about whether it can be read now
    (issue #51).
- a **file** record (`apply_file_change`) is read with hard links in mind. A
  record carries only one of the file's names, and NTFS may journal a change
  under *any* of them, so:
  - a *new-name* record renames exactly the name from the matching old-name
    record, removing that old path even if the tree never knew it. Without
    an old-name record, a file with one known name is moved from it;
  - a `HARD_LINK_CHANGE` record adds its name, then every known in-scope name
    is checked on disk: missing ones are removed from the index and the tree
    (never the last name);
  - any other record naming an unknown name *adds* it. It is never a move,
    because moves always come with rename records;
  - every in-scope name is then stat-ed and upserted (`refresh_links`),
    because all names share one size and timestamps. A missing name is
    removed from the index but stays in the tree, because a parent
    directory may have been renamed since the record was written.
- Within one buffer, a file is stat-ed once, however many records it has
  (`Buffer::read_files`), unless its names changed: every record in the
  buffer was written before the buffer was read, so one read reflects them
  all.
- A name added, removed or renamed in a directory changes the directory's
  times, but NTFS journals only the entry, with the directory as its parent;
  no record names the directory (issue #110). So the parent of every create,
  delete and rename record (the old parent for an old-name record), and for
  a `HARD_LINK_CHANGE` the directory of every known name before and after
  it, is gathered (`Buffer::parents`), whatever the scope says about the
  entry: an excluded file still changes its directory. After the buffer's
  records, `refresh_parents` reads each one that has not had a successful
  read of its own record in the buffer (`Buffer::refreshed`), is placed by
  the tree, is in scope, is not under `\$Extend`, has a row in the index
  (only a row is refreshed, never added: the tree can still name a directory
  whose row an earlier buffer removed, until its rename records come) and is
  not at or below a path the buffer removes. It reads it by file ID
  (`FileIdReader::metadata`), so that it is the directory the records named
  and not whatever has its path now, and indexes its metadata at the tree's
  path; only a directory that is not a link counts (the tag is read for a
  reparse point). A directory that is gone, unreadable or no longer a
  directory is left alone: no removal, no condition, since later records or
  the next scan say what became of it. The reads are part of the buffer:
  its delta and its position are committed together, and the stop flag is
  checked between buffers, before each volume's, not during one. A stop
  that arrives while a buffer is applied may have cut short a walk the
  buffer needs (the destination of a moved directory), so that buffer is
  abandoned (`Interrupted`): its position is put back, nothing of it is
  committed, and the scanner saves nothing more before it stops, since the
  live tree already holds the buffer's changes; the next start reads those
  records again from the saved position. These are
  not the only ways a directory's times can change (its own records, such
  as setting its times, go through the ordinary path above).
- Replay never indexes a path under the volume's `\$Extend` (`ntfs_internal`):
  a record placed there removes the path and raises nothing. That directory
  is NTFS's own and no directory listing shows it, so a scan never indexes
  what is in it; replay can place it by file ID, and used to index the
  transaction log NTFS writes at shutdown, the one path a resumed index had
  and a rebuilt one lacked (#1). It also holds `\$Extend\$Deleted`, where
  NTFS moves a file that is deleted while still open until its last handle
  closes; such a file cannot be opened (the attempt fails with access
  denied), and it used to raise a "metadata unavailable" warning that kept
  the index incomplete for as long as the file lingered.

A record that cannot be placed puts its ID in `unresolved`; the ID leaves
the set when a later record for the same file places or deletes it, since
nothing is then missing from the index any more. While the set is not empty
the index may be missing a change until the next scan, so the volume's saved
state is not one to resume from (`VolumeJournal::has_unresolved`). A
directory renamed from an
origin nothing can work out is different: what the index held at the old path
is stale wherever that was, so it is counted (`lost_origins`) until a full
scan. `record_journal_counts` turns these into the `journal:` condition
(`journal.unplaceable`, a warning, counting the entries) and the non-Unicode
set into the `non-unicode:` condition (`scan.non_unicode`, info). A path that
a record names and whose metadata cannot be read is a path issue,
`scan.access_denied` or `scan.failed`.

For the store, a journal gives its `checkpoint` (volume, root ID, journal
ID, next USN, and `renaming` as of that USN: a buffer can end between the
two records of a rename, and the old name is in the first record only, so
a restart there carries on with it, issue #96) and, per batch, a `VolumeChange` (`take_change`): the
checkpoint plus every file whose names the batch changed, with all the names
it has now. The tree records which files those are (`track_changes`,
`take_changes`) once it has been saved whole (`VolumeJournal::saved_whole`),
and can be rebuilt from its saved names (`VolumeTree::restore`). A change is
handed over once: the caller saves it with the batch's entries or, failing
that, saves the whole volume later. A batch that changes no entry still moves
the position and the names. A journal is picked up where an earlier run left
it (`VolumeJournal::resumed`, from the store's checkpoint) or follows its
volume into a new index that already holds the volume's records
(`VolumeJournal::moved_to`: position, renames under way and what could not be
placed are kept, since nothing about the volume changed). An earlier `usn-cursors.json` file is
no longer written; a leftover one is deleted at start.

**`metadata.rs`**: `entry_from_path` stats a single path, exactly as spelled
([`verbatim`](../compass-windows.md#paths-read-as-they-are-spelled)), into an
`Entry`. The entry's attributes come from the same read as its size and times, never
from the journal record: replay reads metadata after the buffer's records
were written, and even the last record can carry older attributes (issue
#199: a file created and then made sparse or hidden in one buffer kept its
creation attributes). A record's `DIRECTORY` bit still decides which
branch handles it. A rebuild takes attributes from file-system queries too
(the listing, or the file's own record), not from the journal.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
