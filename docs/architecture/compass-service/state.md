# `compass-service`: index state

None of these four call Windows APIs; they model the index and its health.

**`state.rs`: `State`**, shared as `SharedState = Arc<RwLock<State>>`, holds:

- `search`: the `SearchIndex`, as an `IndexCell` (`Arc<RwLock<SearchIndex>>`).
  `State::index()` returns a read guard and `State::index_cell()` a clone of
  the cell, for whoever follows a volume's files in it (the journals'
  `VolumeTree`s). Helpers `new_index_cell`, `read_index` and `write_index`
  make a cell and lock it (a poisoned lock is not fatal: every change to the
  index is complete when its call returns). The index has a lock of its own
  because replaying a journal record changes what is known of a volume, and
  that must not wait for the state ([§6](../../ARCHITECTURE.md#6-threads-and-locking)).
  The lock order is the state, then the index, never the reverse;
- `units`, what is indexed volume by volume (`set_units`, [indexing](indexing.md)), and `scans`,
  the outcome of the last scan of each unit by its key (`UnitScan`: whether
  it was complete, and its conditions; the empty key holds what a full scan
  found that belongs to no unit, `scan.no_roots`). A resumed unit counts as
  scanned (`resume`). A `UnitScan` also holds what must go when the scan
  does (issue #41): how the unit is `followed`, by the journal the scan
  really left or by a watch (a foreground service raises no condition for the
  second, so it cannot be told from the conditions), when it was scanned
  (`scanned_unix`, saved with its note and so kept by a resume and by
  parking), and when its journal was last seen read to its end
  (`caught_up_unix`). A scan that is withheld leaves the first unknown and
  the times empty. `scan_in_progress` and `scanning`, the units in the
  scan, `last_full_scan_unix` (a scan of every unit) and
  `last_rescan_reason`;
- `last_update_unix`, the time of the last change of any kind (a scan, a
  partial NTFS publish, or an incremental delta), and `updates`, the same by
  unit: when the index last took in something read from it, whether or not
  that changed a record (`note_update`, called by `commit_delta` with the
  delta's unit). `names_only` holds the units whose names a running scan has
  published before their metadata, until that scan ends;
- two more maps of `Condition`s, which with the scans decide completeness
  ([§5](../../ARCHITECTURE.md#5-completeness-when-results-are-trustworthy)):
  `path_issues` keyed by path identity (from the incremental scans: a path that
  could not be read), and `issues` keyed by category and of any severity:
  `watch:<root>`, `journal:<unit>`, `journal-read:<unit>`, `persist`,
  `store-corrupt`, `cache`, `replay` and `metadata-pending`. A condition
  belongs to the unit holding its path, or the unit its key names
  (`unit_of_key`, `issue_owner`); the store's, the cache's and the replay's
  belong to none, and so does one of a unit that is not indexed any more;
- `fingerprints`, who the volume of each unit was when what the index holds
  of it was verified (`State::fingerprint`, `set_fingerprint`; issue #39): by
  a resume that found the saved identity on its letter, or by a scan whose
  drive positively held it. It is saved with the unit's note, never taken
  from whatever is on the letter now ([drives](drives.md));

The fields are private: every change goes through a method that owns that
transition (`loading`, `publish_cached`, `resume`, `begin_full_scan`,
`publish_partial`, `finish_full_scan`, `apply_delta`, `set_issue`,
`replace_watch_issues`, `depart`, `arrive`, `set_missing`,
`set_unreadable_drives`). `depart(unit,
volume, missing)` is a unit whose drive went away (issue #94), in one step
so no search sees part of it: its records leave the index, and so does what
the index knows by ID of its volume's files (`SearchIndex::forget_volume`,
given the journal's `VolumeId`, or found by the volume's root,
`volume_at`, when no journal follows it any more), its last scan and every
condition that belongs to it. Otherwise a volume parked in its place would
get its names. `await_probe` marks a unit whose drive changed while it was
read: until it departs or a scan of it is published, the index is still
indexing (`awaiting`; a `FullScan`'s `awaiting` are the units whose scan
ended so). `missing` is empty for a drive found automatically, which
thus leaves silently; for roots listed in `config.json` it is one
`scan.drive_missing` warning per root, filed under `missing:<root>`
(`set_missing` files them at start). `arrive` takes a unit in again and
clears those warnings. `set_unreadable_drives` replaces, after each drive
poll, the `scan.drive_unreadable` warnings ([drives](drives.md)), filed under
`unreadable:<drive>`; only the polls set or clear them, so a whole scan keeps
them. `set_unopened` replaces with them the drives a client may recognise,
and `served` keeps the units whose entries were ever published
([drives outside what Compass indexes](drives.md)). A reply leaves out the `missing:` warning of a root on such a drive,
which is there, though `complete` still counts it. `finish_full_scan` takes
a `FullScan` whose `index` is the cell the scan built, which its journals already refer
to (it holds the units the scan kept as they were), and the outcome of each
unit it scanned, and logs what changed (below). It settles the path and
category conditions of the units it scanned and leaves the others' alone;
a full one (`whole`) settles everything but the watch and store conditions
and sets `last_full_scan_unix`. Its `unreadable` are the paths the scan
was denied, each a warning with its path: they become path conditions
(`path_issues`). A unit's `complete` means its scan covered everything but
them, and `State::complete()` still counts them, so such an index answers
`complete = false` without being due for another scan. `publish_cached` and `publish_partial`
put a new cell in place; `publish_partial` makes one volume's names
searchable during a full scan before their metadata is known, with the
`metadata-pending` info condition. A full scan's conditions are those of
the units it scanned: the watch conditions are re-evaluated by the watch
sync (`replace_watch_issues` drops the conditions of roots no longer
watched and keeps those filed under `kept`), the store's by
`Persistence::report`, and a missing drive is not something a scan settles.
A unit whose scan ended unconfirmed waits for a probe again.
`apply_delta` first drops the records under the directories the delta lists
as moved, then applies removals and upserts to the index. A host starts in `State::loading()`:
no results yet and a `cache` condition (`index.loading`) saying that the
cached index is still being read, which `publish_cached` clears.

`set_issue(key, Option<Condition>)` sets or clears the condition under a key
and logs only real changes: the condition, at its severity and with its code,
when it appears or changes, and `resolved: <key>` when it clears. (It
replaced `set_issue` and `set_notice`: a notice is now an info condition.)
A change of only a condition's count is stored but not logged (user
decision, issue #166): `changes::alike` compares severity, code, path and
the message without its count, which `changes::reason` removes only where
the producer put it: the ` (and N more)` of `delta::summarize`, and the
two counted messages built by `changes::Counted` (`journal.unplaceable`
and the scan's `metadata is unavailable for N NTFS files`). Any other message
is compared whole.

**What a scan or a delta logs** (`changes.rs`, issue #166). `finish_full_scan`
and `apply_delta` compare the conditions they replace with the ones they put
in, and log the transition, not the conditions they hold; each returns the
`Changes` it logged. A condition is keyed by its path identity and code,
whichever map holds it (a unit's scan conditions or `path_issues`: a denied
folder moving from one to the other is a change, not a recovery), or by its
unit and code without a path; a key holds a multiset, so identical
conditions count, and the scan's `unreadable` is compared as the map it
becomes (one per path). What is new or changed under a key is logged,
grouped as replies are (`aggregated`, after the comparison, so an unchanged
scan logs nothing however many conditions it holds). A key that is gone is
logged as cleared only with evidence for it:

- its owner is vouched for: a scan vouches for the units it scanned whose
  outcome is not withheld for a probe (`awaiting`), and a whole scan for the
  unit-less `scan.no_roots`; a delta always does. A path of no unit, or of
  a unit the scan kept, is dropped silently, as is everything of a withheld
  unit;
- the same read reported no blocking condition (`scan.access_denied` or
  `scan.failed` at any severity, `scan.no_roots`) at the path or above it, or
  without a path in its unit: a child the scan never reached because its
  parent is now denied says nothing;
- the wording follows what was read: `<path> can be read again` for a denied
  or failed path that the scan's new index holds, or that the delta itself
  upserted (an index slot left from before is no evidence, and the delta
  folds the key of an upsert only when a condition there is a candidate);
  otherwise the neutral `resolved: <code> <path>` (`resolved: <code> <unit>`
  without a path), removals included, since a removal from the index does
  not prove the path is gone.

Cleared lines are grouped per code, eight and then a count. Of the
category conditions a scan drops, only `journal:<unit>` is logged
(`resolved: <key>`), when its unit is vouched for: a rebuild reconciles the
entries the journal could not place. `journal-read:` and the others are
dropped silently; a journal reader recovers only by reading.

What the state derives from the conditions (the rules are in [§5](../../ARCHITECTURE.md#5-completeness-when-results-are-trustworthy)):

- `complete` is not indexing, the last scan of every unit complete, and no
  condition of severity warning or above whose code does not start with
  `store.`. Info never counts, and the store's conditions never do: a store
  that cannot be written leaves the index right, only unsaved (user
  decision, issue #20).
- `indexing` is a scan running, a unit waiting for a drive probe
  (`awaiting`) or never scanned, or the `cache` or `replay` condition present:
  whether the index is still changing on its own. A unit that was never scanned
  has a scan or a resume coming, or is held until a probe finds its volume; if it did
  not count, a start would be neither complete nor indexing between the cache and the first
  scan (issue #278). A unit waiting on an unreadable drive
  does not count (issue #228): nothing changes there until someone unlocks
  the drive or its program ends, however long that takes. What stays
  incomplete once none of these runs is a lasting gap, which clients need
  not keep asking about (issue #5).
- `due()` (a `Due`: some units, or all) is what makes the scanner scan a
  unit ([§4.3](../../ARCHITECTURE.md#43-live-updates)), what keeps a unit's saved state from being resumed, and what
  `Persistence` checks before lifting that mark: the unit's last scan did
  not complete its coverage (or there was none), or a path condition other
  than an unreadable one, or a category condition of severity warning or
  above that is not the store's, belongs to it. A gap that belongs to no
  unit makes every unit due. A missing drive (`scan.drive_missing`) is not
  a reason: no scan can read it, and with every listed root missing nothing
  is due at all. The warning of an unreadable drive is not one either; a
  unit there that was never scanned stays due for that, and is held until
  the drive opens. An unreadable path (`scan.access_denied` with a
  path) is not a reason: a scan cannot read it until someone changes the
  permissions, so it is recovery state instead. Resume safety is thus apart
  from search completeness: an index whose only gaps are denied paths is
  incomplete and resumable.
- `recovery()` is those unreadable path conditions, saved with the index
  ([the store](../compass-core.md#store-the-sqlite-cache), [index state](#) `Persistence`), and `unreadable_paths()` their (identity key,
  path) pairs, which the scanner retries ([§4.3](../../ARCHITECTURE.md#43-live-updates)). `resume(last_full_scan,
  recovery, units)` marks the resumed units scanned, restores their saved
  paths as path conditions and logs `restored N unreadable paths from the
  saved index` and the conditions ([§4.1](../../ARCHITECTURE.md#41-startup)).

The conditions in a reply are ordered most severe first, then in the order of
their sources. Each code at each severity is listed at most 8 times; one more
condition of that code and severity stands in for the rest, with their
`count` and the message "N more of this kind omitted" (the stand-in takes
the place of the first of them, and what each code says about completeness is
kept), so thousands of unreadable folders become a few paths and a number. A reply holds at most 32
conditions: past that, the last is `conditions.truncated`, whose `count` is
the number of occurrences it stands for, whose severity is the worst of the
conditions it replaces, and whose message reads "N additional warnings
omitted". Within a severity the order of the sources is kept. `warnings`
holds the messages of the same list, for clients that predate conditions.

**`state/viewer.rs`** answers an account that may not see everything ([who](ipc.md#linux-the-unix-socket)). A
`Viewer` is the account with the way to each root, and its `Eyes` the same for one state of the index.
`query_for` and `status_for` take it; without one they answer in full. For such an account:

- A condition with a path is told only if the account could see the path, or could list it if it is a
  folder. `scan.failed` and `scan.access_denied` may name and count what is below their path,
  so their text is replaced and they count one. This is done before they are aggregated, or "N more of
  this kind" would count what is hidden. A condition without a path is told as it is, so **no such text may name one**.
- `complete`, of the whole and of a volume, comes from the conditions that are told, from `indexing` and from whether each
  unit was scanned, not from the scans' own flag: never incomplete for a reason that is not said.
- A volume is listed if the account could see or list one of its roots. Files and folders are counted through the
  sight, `last_rescan_reason`, which may name a path, is left out, and `limited` is true.
- What the inotify watch says when it ends names the root alone, not the folder below it.

**`state/volumes.rs`: `State::volumes`** makes the `volumes` of a status
(issue #41), read from the maps above and not from the reply's conditions,
which are capped:

- one row per unit, then one for each drive with an `unreadable:` condition
  and one for each drive with `missing:` roots (several roots, one row),
  unless a row for that drive is there already. These two have no counts, and
  give way to the unit's own row when it arrives;
- a unit is `unreadable` when its drive is; otherwise `indexing` while the
  cache loads, while it is in the running scan, waits for a probe
  (`awaiting`), has a root hidden from search (staged), or was never scanned;
  otherwise `ready`;
- it is `complete` when it is ready, its scan was complete and nothing
  outstanding belongs to it (`issue_owner`, `unit_of_key`): the rule of
  `State::complete()`, for one unit. A gap that belongs to no unit leaves the
  index incomplete and every volume complete;
- `denied` adds up the `count` of its `scan.access_denied` conditions, since
  a retried folder is one condition for all it was denied below
  (`delta::summarize`); a folder that failed for mixed reasons is
  `scan.failed` and not counted;
- the counts are one pass over the index (`SearchIndex::count_under`), with
  the hidden entries, made when a status is asked for and never kept. They,
  the total and the hidden paths are read under one index guard (`Held`): a
  parked volume's entries are inserted under the index lock alone, so a second
  read could count more on a volume than in the whole index.

A status can be read between any two steps of the scanner, so a unit must not
look ready between them: `resume_unit` hides the unit's roots under the same
state guard that calls it scanned, and a staged unit that is refused is made
to wait for a probe before its entries go and its roots are revealed
(`reveal_staged`).

`caught_up_unix` is an observation of the scanner, not of the drive: after
each drain of the journals, and after `reveal_staged`, it notes the units
whose journal had nothing more, with the time the drain began
(`Scanner::note_caught_up`). A staged or held unit is left out, since what
was caught up is not served. A client shows now minus that time as an age.

**`delta.rs`: `Delta`** accumulates removals, upserts, and per-path issues and
notices in the order they were observed. The index and the store apply *all
removals before all upserts*, so `Delta::remove` drops any earlier pending
upsert beneath the removed path. That makes the batch equal to sequential
application: a file created and deleted within one batch is not resurrected.
A removal discards the pending conditions under its path too.
It also has a `moved` list of directories (volume and file ID) that moved:
the index moved their nodes, and their records with them, when the journal
record was replayed, so that those records now sit at the new location
though nothing has indexed them there. `apply_delta` drops them
(`clear_records_under`) before the removals and upserts, and the rescan of
the destination, which is among the upserts, indexes the directory afresh
from the disk; stale records never outlive it. The store knows nothing of
this: it is still updated by path, the old path's range deleted and the
rescanned entries upserted. A delta says explicitly what settles a path
condition (issue #51): a removal settles the conditions at and under its
path, a rescan (its `rescanned` list) those of them that belong to the same
unit as its path (a link below it is a unit of its own that the rescan did not
read, issue #211), and a file's upsert those of that file. A directory's upsert settles nothing, since it reads the directory's
own metadata, not what is in it, which is what its conditions are about.
`apply_delta` logs what changed as a scan does (above): a denied path it
settles is `<path> can be read again` only if the delta upserted that very
path, `resolved: <code> <path>` otherwise, and nothing
under a path the same delta found denied. `finish` converts it into `DeltaParts` for
application. `rescan_into(path)` reads a path that a watch reported, that a
journal record moved, or whose denial is retried. It reads the path as a walk of its
root would reach it (issue #126). `settle_unreached` first reads every folder
between the deepest root the path is under and the path, by
`Scope::link_above`. A link among them means the root's walk lists that link
and stops there, so the path is removed. A folder that is gone also removes
it, and one that cannot be read is an issue for the path; in each case
nothing is walked. `watched_delta` runs the same check before it reads the
reported path itself, which would go through the link. A link put on the way
after that check makes the walk refuse its start (`start_refused`, issue
#120): nothing was read, so the path is not marked rescanned, a saved denial
stays, and `settle_unreached` runs once more, which removes the path if the
link is above it. A watched path is read with `replace_into`, which first
removes everything the index holds at and below it, but only once the walk
has read it, so a refused start costs no rows. Otherwise
`rescan_into` marks the path rescanned (its conditions are settled, and the
rescan reports what is still wrong), then
walks the subtree with `Scope::walk_from` (a configured root follows its own
link; any other start that is a link is upserted as an entry, not walked,
with whatever the index held below it removed first, since the retry of a
denied path does not remove before reading; removals are applied before
upserts, so the link itself stays; a directory keeps what it holds that the
walk did not reach) and upserts everything in it,
recording what it could not read
as one summarized path issue: a condition for the path with the first
message and a count of the others, `scan.access_denied` only when every one
was denied (that code is saved as recovery state and retried on its own, [§4.3](../../ARCHITECTURE.md#43-live-updates))
and `scan.failed` otherwise. A path gone before it could be read (usually a
short-lived directory) is a removal like any other, not a gap in coverage,
though a walk would report a missing root as a warning. A stop request
discards the partial walk.

**`scope.rs`**: `Scope` is a borrowed view of what is indexed (roots,
exclusions) plus the stop flag.

- `contains(path)` is the in-scope test; `walk(roots)` is the scoped,
  cancellable directory walk, `walk_into` the same walk handing each entry to
  a callback, and `walk_with_refs` that walk reporting file references.
  `walk_from(start)` walks one path at or below a root: a configured root
  follows its own link, and any other start goes through `scan_below_root`.
  `link_above(path)` gives the first link between the deepest root `path`
  is under and `path` (issue #126), its parent included and neither the
  root's own path (a root follows its own link) nor `path` itself, and
  `None` for a path under no root; a component that cannot be read is an
  error. It says what became of the path; that no link is followed is the
  walk's own open to ensure ([the walker](../compass-windows.md#the-directory-walker)).
- `OwnedScope` is the worker's owned copy that lends out `Scope`s.
- The path helpers `identity`, `path_eq`, `path_is_under` and
  `remove_key_subtree` all compare by identity key, so they agree with the
  index and the store.

**`persistence.rs`: `Persistence`** wraps the `Store`, a record of a failing
store (`failing`: since when, how many attempts, why, when to try again; the
store is "dirty" while it is set) and, after an unusable database was set
aside, why (`corrupt`). The store is opened lazily, by the scanner thread, so no failure of the cache can
keep the host from starting ([§4.4](../../ARCHITECTURE.md#44-persistence-failures)).
The cache only saves a start from serving nothing until the first scan
finishes, so no failure here stops the host. A database file that is itself
unusable (corrupt, or written by a newer Compass) is set aside by `open_store`
and `quarantine` as `index.db.bad`, replacing an earlier one (a new database
is worth more than a kept copy, so a failure to rename does not stop it), with
its write-ahead log and rollback journal, which describe the old file,
removed; a failure of the environment (a locked file, an access check, a full
disk, a directory in the database's place) leaves the file alone and is
retried, the index served from memory meanwhile. Besides the entries the store
holds what a later start needs to carry on instead of scanning again: each
volume's names and journal position, saved in the same transaction as the
entries they describe, and the `Notes`. A `UnitNote` has the unit's scope
(what `Scanner::scope_note` says; a start with another scope cannot resume
it), whether it is resumable (followed through a journal, nothing outstanding
that only a scan settles, `State::due`), when it was last scanned in full
(`scanned_unix`, absent in a note saved before issue #41) and the volume's
fingerprint as last verified. The fingerprint is `None` in a note saved before it was kept, which
keeps the checks of that time (letter, journal ID, root ID), and for a volume
without a GUID. An index saved before notes were kept by unit has none and is
not resumed.

Entries and denied paths are stored only for a *stored* unit: one with a
journal position in the store once the write in question commits (the
journals a whole save is given, or the store's volumes plus those of the
delta), or one `keep` holds. Every other unit indexed now is *left out*
(`left_out_roots`, `left_out_units`, issue #106): a watched unit never
resumes or parks, so its rows would be written on every change and never
read. Its note is still saved. A journal position is what makes a unit
stored, not its note being resumable: a journaled unit with something
outstanding stays stored, since it can become resumable. A left-out
unit can be nested in a stored one (a root that is a link, in the drive that
holds it, [indexing](indexing.md)), never the reverse, so a path is left out
when it is under a left-out unit's root, for whole saves and deltas alike.

- `load_into` opens the database and publishes what it holds of the units
  the start resumes, and nothing else (`State::publish_cached`, [§4.1](../../ARCHITECTURE.md#41-startup)),
  checking the stop flag as it reads; then it forgets in the store the
  saved units that are not indexed any more (`forget_unit`, one transaction
  per unit, so a stop between two leaves the others for the next start).
  `still` is asked of each unit resumed once its entries are loaded, right
  before they are published: one whose letter no longer holds its volume
  leaves `resuming`, with any unit resumed under it, nothing of them is
  published, and the store keeps what it holds of it (`keep`) until a probe
  tells what happened. What the cache holds of a unit scanned at this start
  is not read: no journal says what changed while no host ran (user decision,
  2026-11-28, issue #39). Entries of a volume mounted in a folder of a unit
  resumed are that volume's (`unit_of`). What is published is staged (hidden
  from search with `SearchIndex::hide`) until `Scanner::reveal_staged`. Any
  failure publishes an empty index and is recorded as a persistence
  issue, retried; `load_into` returns false when `keep_going` ended the load
  (a stop request).
- `replace_all(index, journals, notes, units)` saves a finished scan with
  `Store::save_index`: the store is brought to `index`, less what is under
  the roots of the given `units` that are neither followed by one of
  `journals` nor kept (`LeftOut`), every journal's volume
  (its names, taken from the same index, and its position) and the `Notes`:
  for every unit (`UnitNote`) its *scope* (its roots, the exclusions that
  matter to it, the backend and a format number) and whether it is
  *resumable*, when the last full scan finished, and the *recovery* state
  (`State::recovery`, saved with `Store::save_index_with_recovery`). A scan
  of some units passes the kept units' notes and recovery state as the live
  state has them, so the save keeps them.
  Only what differs from the store is written ([the store](../compass-core.md#store-the-sqlite-cache)). If the database turns out to be
  unusable it is set aside and the save is repeated against a new one.
  The units `keep` holds (whose fate no probe has told yet, [§4.2](../../ARCHITECTURE.md#42-full-scans)) are left
  as the store holds them, with their saved notes in place of whatever
  `notes` says (`Store::save_index_keeping`), until `release` (a confirmed
  scan of the unit is about to be saved, or its parked state was resumed),
  `park_unit` or `forget_unit`; a unit one of the given journals follows is
  released by any save and by `commit_delta`, since the live state is its
  own then, and a new database after a faulty one holds nothing to keep
  (`replace_faulty_store`). `commit_delta` never marks a kept unit's note.
  The units left out are worked out again for the retry against a new
  database, with nothing kept: a unit kept with live entries and no journal
  (an unconfirmed batch that a scan of another unit copied) is left out of
  the new database rather than saved without a position.
- `save_scanned(index, scanned, kept, notes, units, scan)` saves a scan of
  units alone ([indexing](indexing.md)) from the scan's own index,
  before it is published: the scanned units as `replace_all` would save
  them, and every other unit left as stored (`save_index_keeping`), so the
  save reads and writes only the scanned units' rows. That equals a whole
  save only if the store already holds the others as the live state does:
  each unit a kept journal follows at its journal's position, each unit no
  journal follows with no position (its rows are deleted, as a whole save
  leaves it out). `admits_scanned`, asked before the scan, reads the
  store's positions to check this, and also refuses when the store is
  failing, a kept journal has unsaved changes or follows a unit `keep`
  holds, or a kept root is inside one of a scanned or unfollowed unit; the
  reverse, a link's unit inside its drive's, is passed to the store as a
  folder of the kept subtree saved as usual. When refused, the scan copies
  the others as usual. The kept journals are not
  replayed while the scan runs, so the answer holds at the save; the save
  checks the positions again in its transaction all the same, and the store
  refuses with `NotAsKept`. `save_scanned` returns whether it committed. A
  failure is recorded as a failed write (`store.write_failed`, the whole
  index saved by `retry_snapshot`), due at once when the store refused or
  was faulty (set aside first), since only a whole save mends it.
- `saved` and `load_tree` read that state back for a resuming start ([§4.1](../../ARCHITECTURE.md#41-startup)).
  `load_tree` is given the live index cell, which already holds the cached
  records, and `VolumeTree::restore` adds the volume's saved names to it.
- `commit_delta` writes a delta to the store and then applies it to the live
  index. The store gets only what is not under a left-out unit's root
  (upserts, removals, rescanned paths and denied paths; the live index gets
  the whole delta), and when nothing is left for it, no transaction runs, so
  a watcher's change writes nothing to `index.db`. Which units are left out
  is read from the store's journal positions; a failure to read them is a
  failed write like any other (and a faulty database is set aside), never
  taken for "none left out". Entries and paths are copied only when some
  are left out. With the journals the delta was read from, the same transaction
  also saves the names those records changed and the position reached. A
  delta that leaves something outstanding on a unit (a path that failed to
  be read for a reason other than denied access, a record that could not be
  placed) marks that unit not resumable in that same transaction; one whose
  unit cannot be told marks them all. The paths the
  delta was denied are saved as recovery state in it
  (`apply_checkpointed_with_recovery`) and do not mark it; reading one again
  later (a rescan) removes its row, with the live condition. When nothing is
  outstanding on a unit any more (`State::due`) the mark is lifted by a
  later, separate write, after a delta from the unit's journal, so an
  interruption in between only costs the next start a scan of that unit. If the store write fails, the live index is still updated,
  the store is marked failing, and `report` raises `store.write_failed` (key `persist`). While
  failing, incremental writes are skipped (the store no longer mirrors
  memory). Instead, `retry_snapshot` brings the whole store up to date with
  the live index and the journals' names (through `replace_all`, so only what
  differs is written, with the recovery state and every unit's notes
  recomputed from the live state) on a back-off, until it succeeds ([§4.4](../../ARCHITECTURE.md#44-persistence-failures)).
  The first retry comes 15 s after a failure and the delay doubles up to
  5 min (`retry_delay`). The snapshot is written under the state's read lock
  rather than from a copy: searches still run, and only the scanner thread,
  which is the one calling, ever takes the write lock. A new database cannot
  take a delta, so after a replacement the whole index is saved at once,
  without waiting for the back-off; the replacement's `store.corrupt` clears
  once it holds the whole index, and a database set aside and rebuilt
  within one save is recorded only by that condition.
- `forget_unit(key, roots)` removes a unit that left (issue #94): its
  entries and denied paths under `roots`, its volume's names and journal
  position, and its note, in one write; it stops keeping the unit. A failing
  store is left alone, since it is rewritten from the live index, which no
  longer holds the unit, once it works again. `park_unit` first exports what
  the store holds of the unit to a file of its own in `parked_folder` (with
  the note and `departed_unix`; written under another name and renamed, so a
  parked file is either complete or not there; what was parked of the volume
  before, from another letter or with another journal, goes) and then forgets
  it; nothing
  is parked while the store is failing, since it does not hold what the live
  index does, or when the volume has no saved journal position, and the
  unit has left the store either way. `park_unit_keeping` is it for a unit
  whose volume could not be told at start: when it cannot be parked, the unit
  stays in the store unserved (`keep_roots`, with the units indexed now whose
  roots under its own are saved as usual) instead of being forgotten.
  `find_parked` gives the file parked for the volume now mounted for a unit:
  the one with the same fingerprint, from whatever letter, or else one parked
  from this letter with this journal before fingerprints were kept; one gone
  for 30 days or more at `now_unix` is not found and is deleted. `unpark`
  copies it back into the store in place of whatever the store holds under
  the unit's roots, with the unit's note, in one write; a volume parked from
  another letter has every path moved to the new one as it is read, and its
  note's scope with them. The file stays until the caller accepts the resume
  (`parked::remove`), since until then a later try resumes from it. Nothing
  is moved while the store is failing, and a failure leaves the file and the
  store as they were and is not taken for a fault of `index.db`, since it may
  be the parked file's: the unit is then scanned. `prune_parked` deletes the
  parked files that are too old or past the budget (`parked::prune`).
- `report(&mut State)` publishes the store's two conditions: `store.write_failed`
  (a warning at the first failed write, an error once it has kept failing for
  10 minutes) and `store.corrupt`. Neither makes the index incomplete ([§5](../../ARCHITECTURE.md#5-completeness-when-results-are-trustworthy)).

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
