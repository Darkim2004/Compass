# `compass-service`: watching a tree on Linux

`linux/inotify.rs`, `linux/budget.rs` and `linux/pin.rs` (issue #217) are what
stands behind `platform::TreeWatcher`, `WatchLimits` and `Pin` on Linux, unless
one mark can [follow the whole disk](fanotify.md): in a host that a user starts, and
in the service on file systems other than ext4, XFS and btrfs. The
records of the watched roots, their recovery and their conditions are the same
on both systems ([drives and watched roots](drives.md)); this is only the source
of the changes.

inotify watches one folder at a time, not a tree. So the source keeps a watch
per folder, adds them as folders appear, and must never leave a gap between what
the scanner has read and what is watched.

**Why not `notify` here** (9.0.0, tried on WSL 2):
- One folder that cannot be read is an error after which the root counts as no
  longer watched, so a home with one such folder never stayed watched.
- It adds the watches of new folders only once the queue is empty, and reports
  the folders it finds there but not the files. With four busy writers, 20 rounds
  of 20 ended with files missing from the index.
- A folder made during an overflow stays unwatched for good.
- It cannot leave out an exclusion or a mount.

It remains the source on Windows, where one handle covers a whole tree
(`windows/watcher.rs`).

## No gap

**A path goes to the scanner only after every folder at or below it that the
walk would enter has its watch.** The scanner then walks that path again. What
was there before the watch is found by that walk, and what comes later is an
event.

- `Tree::enter` opens a folder below the root's handle without following a link
  (`HeldRoot`, the walk's own way, [the walker](../compass-windows.md#the-directory-walker)),
  adds the watch through that descriptor (`/proc/self/fd/N`), and only then lists
  the same descriptor. The path, the watch and the listing are so of one folder. By
  path they would not be: with `sub` replaced by a link to `real`, a watch on
  `sub/x` is the one `real/x` already has, and forgetting `sub` would end it.
- **A name that is new, gone or renamed** (`CREATE`, `MOVED_FROM`, `MOVED_TO` of
  a folder): everything known at or below that path is forgotten, what is there
  now is watched, and the path is sent. One rule covers a folder made, moved in,
  out or within the tree, replaced by a link, and two folders exchanged. The two
  halves of a rename need not be matched, since the scanner reads both paths.
- **A folder whose attributes change** is entered again: a change of its mode may
  let it be read, or let what is below it be reached. Below it only folders that
  have no watch yet are entered. The root's own change has no name, since nothing watches
  its parent; only its row is read again (`Changed::folders`).
- **A folder that is gone, is a link by now or may not be read** is skipped; the
  walk says what it could not read, and an event tells when that changes.
- **A folder below the root that fails to be read** for any other reason (`EIO` on a damaged
  one, issue #330) is left out, and the rest of the root is watched. The walk
  fails there too and says so (`scan.failed`). No event tells that it can be read again, so `Tree`
  remembers it (`unread`) and tries every 15 minutes, on the watch's own thread: once it is
  watched its path is sent, as for a folder that is new. It is forgotten only when it was
  entered or is gone. Which errors these are is not
  listed, because each file system has its own for damage (`EINVAL` in ntfs3, `EUCLEAN` in ext4).
- **A folder whose listing fails halfway** is entered as the walk enters it: it has its watch, which comes
  before the listing, and so have the folders that were listed before the error. It is remembered all the
  same, since traversals from above skip what has a watch. When a retry fails again but
  finds more folders than the last, the path is sent for them.
- **What is not about one folder ends the watch**: an error on the root itself, one in adding a watch
  that is none of those skipped above, or a shortage of descriptors or memory (`EMFILE`, `ENFILE`, `ENOMEM`), which would leave out
  healthy folders by the thousand.
- **`Folders`** maps descriptors to paths and, in order, paths to descriptors, for
  "all at or below". inotify gives a folder it already watches the same
  descriptor, so the last path it was entered by is the one kept. Events of a
  forgotten descriptor are ignored: the event that dropped it has its path read.
- **Exclusions and mounts** ([mounts](mounts.md#mounts-below-a-root)) are
  left out before anything touches them, as the scan leaves them out. They, and
  the root's own handle (`Ground`), are read again for each batch that enters
  folders, and nothing stays open in between, so the root's file system can be
  unmounted. If another folder has taken the root's place, the watch ends.

## Reading

One thread per root, `compass-watch` (`linux/watcher.rs`, for both sources), sleeps
until there are events or the watch is closed. It reads once, at most 64 KiB (about 2,000 events), updates the
watches, sends the distinct paths, and starts over: a queue that never empties
delays neither the changes nor the close. It wakes without an event only while some folder
is left out, to [try it again](#no-gap).

- **The folder in which a name appeared or went** is sent as well
  (`Changed::folders`), to have its own row read again: its time changed.
- **No pause between reads.** With one, a file written without pause costs less
  processor time, but the queue then overflows with several, and each
  overflow costs a new watch of the whole tree and a walk.
- **`MODIFY`, not `CLOSE_WRITE`:** every write gives `MODIFY` already. A file
  written without pause is read once per round of the scanner (200 ms), and the
  last write is always followed by an event.
- **A lost event ends the watch** (`Report::Ended`), where on Windows an overflow
  is only `Missed`: the event may have been a new folder, which would stay
  unwatched. The scanner then watches the tree anew and walks it, which was due
  anyway, at most every `RECOVERY_RETRY` if it keeps happening.

A watch is armed on the scanner's thread, just before the walk it precedes. On
Linux `start_scanner` leaves it to the first scan, which always follows: it takes
over a second per 100,000 folders, and the host would not answer meanwhile. It is
part of the scan, and told as such: `scan_plan` calls `begin_full_scan` before it,
or a client would take an empty index for one that is not being built. Arming
stops at the service's stop flag, looked at before each folder.

## How many folders

`fs.inotify.max_user_watches` is the limit of a user's account, shared with
editors and the desktop. `Budget` lets Compass take 80% of it, counted over all
its roots and read again each time a root is armed.

**A root that does not fit is not watched at all** (user decision 2026-12-24):
its watches are given back, it says `watch.unavailable` with the command that
raises the limit, and the scan every 15 minutes covers it and tries again. A tree
watched in part would need a state and a condition of its own for each part left
out. The same happens when the kernel refuses sooner (`ENOSPC`), or while running,
when the tree outgrows the limit.

A watch costs the kernel about 1 KiB, counting the inode it holds in memory.
Compass's own table, the time to arm and the cost of busy writers are in
[BENCHMARKS.md](../../BENCHMARKS.md#watching-a-tree-on-linux-2026-12-24).

## A root renamed or replaced

A watch follows its folder, not the name, and a rename of a folder *above* the
root gives no event. `Pin` keeps the root's device and inode, and no descriptor;
`verify` reads the root by its path every 5 s and as a scan is published. Another
folder there, or none, is a loss, and what follows is the same as on Windows
([drives](drives.md), issue #123). Any other error says nothing.

## Known limits

The scan every 15 minutes repairs these:

- Changes made by another machine on a network file system, and writes through a
  memory map, give no event.
- A folder uncovered by an unmount is read at once ([mounts](mounts.md)), but
  watched only if its watch was there before.
- A folder that failed to be read as it was to be watched, but not in the walk that followed, has no
  watch until a retry reads it, and nothing says so.

A folder that is [encrypted and locked](encryption.md) is not watched until it is
unlocked.

And three that it does not repair:

- Paths longer than 4,096 bytes cannot be opened, so what they lead to is neither
  watched nor listed.
- An attribute change of a folder (`touch`, `rsync -a`) has all of it walked again,
  as on Windows.
- What the watch reports while the scanner walks waits in memory, one message for
  each read, so it grows with the writes made during a long walk.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
