# `compass-service`: following a whole disk on Linux

`linux/fanotify.rs`, `linux/watcher.rs` and `linux/btrfs.rs` (issues #220 and #221). In the
service, or a host started as root, on ext2, ext3, ext4, XFS or [btrfs](#btrfs), one fanotify mark follows a whole file
system, whatever it holds.
Everywhere else the source of the changes is
[one inotify watch per folder](inotify.md).

`TreeWatcher::arm` tries the mark first and falls back to inotify, with a line in
the log that says why (only with `CAP_SYS_ADMIN`: to anyone else the kernel always
refuses it).
Both are a `Source`: something to wait on, and `take_batch`, which reads once and
tells what changed. `watcher.rs` has the rest: a thread per root, `compass-watch`,
that waits for events or for the end of the watch.

**What it is worth**, for a disk with many folders: no limit on how many, nothing
to arm, no memory per folder, and [no walk every 15 minutes](#no-walk-every-15-minutes).
The numbers are in [BENCHMARKS.md](../../BENCHMARKS.md#following-a-whole-disk-on-linux-2026-12-24).

## What is told

The group asks for events that name the folder and the entry in it
(`FAN_REPORT_DFID_NAME`, Linux 5.9): created, deleted, moved, written, closed
after writing, attributes changed. A folder comes as a *file handle*, which
`open_by_handle_at` turns into a descriptor, and `/proc/self/fd/N` says where it is.

- **The path is the folder's of now, not of when it happened.** That is what the
  scanner needs, since it reads the path again: a folder renamed since has an event
  of its own, for which both of its names are read. It becomes
  [text](../compass-core.md#names-that-are-not-unicode-nativers) here, as the entry's name does.
- **A handle that opens nothing** (`ESTALE`) is of a folder removed since. Its own
  parent tells that, so it is skipped. This is why only these file
  systems are taken: network ones, FUSE and overlays may call a living folder stale.
- **`ENOMEM` is asked again**, for up to 5 s. While the number of a removed folder is
  on its way to a new one, ext4 answers that instead of `ESTALE`: usually for less
  than a millisecond, once for 40 ms in a minute of folders made and removed on a fast
  disk. It is not taken for `ESTALE`, or a real shortage would lose a change in
  silence; after the 5 s it ends the watch.
- **A folder deeper than a path can be** (4,096 bytes) is skipped. The scan cannot
  open it either.
- **What is outside the root or excluded** is dropped here: the mark covers the
  whole file system, whatever part of it the root shows. The roots nested in it are
  not dropped. One can be another disk's, and once that is unmounted, the folder it
  covered is this disk's to follow. The scanner gives each path to the innermost unit
  anyway.
- **A folder known only by a change to itself** (the name `.`) has its own row read
  again, nothing below it, and so has the folder in which a name appeared or went,
  whose time that changes (`Changed::folders`; inotify sends it too).
- **The parser** (`told`) is a pure function over the bytes read. A record cut short,
  of another version or without its folder ends the watch, rather than being skipped in
  silence. The kernel leaves the folder out when it cannot make a handle.

`CAP_SYS_ADMIN` is what the kernel asks for a mark on a file system, and
`open_by_handle_at` needs `CAP_DAC_READ_SEARCH`. The service lets itself start fanotify in
this form only ([its filter](host.md#the-service-on-linux)). It is called through `libc`
(`linux/handles.rs`): neither `nix` nor `rustix` has it.

## Reading

- **10 ms of pause before a read**, unless the last one filled half the 256 KiB
  buffer. The kernel merges equal events that wait in the queue, so a million writes
  to a file cost the reader 0.008 s of processor time instead of 1.73 s. inotify has
  no such pause, since a queue that overflows costs it every watch.
- **An overflow** (16,384 events by default) is `Report::Missed`: the mark is still
  there, so the watch goes on, and the unit is walked once.
- **Nothing on the disk stays open** between two batches, or it could not be
  unmounted. An unmount within a few milliseconds of a change can still be refused as
  busy, and works when tried again. The root is opened for each, and if another folder has taken its place
  the watch ends.

## btrfs

One btrfs volume holds several subvolumes, each a tree of folders with a device number
of its own, and distributions mount one on `/` and others on `/home` or `/var`. The
volume's top, which holds them all, is normally not mounted.

- **The mark goes on the top** (`whole_disk`): the kernel refuses one on a subvolume
  (`EXDEV`). The top is opened by its handle, which any folder of the volume can do, so
  nothing is mounted. The unit refuses every call that mounts, and also `open_tree`: a
  copy of `/proc` made with it lacks what systemd mounts read-only on top.
- **The handle is made here** (`btrfs.rs`): the folder 256 of a tree, the number of the
  tree (5 is the top) and the folder's generation, which `BTRFS_IOC_TREE_SEARCH` tells.
  Linux 5.10 refuses a handle without the right generation, later ones take 0.
- **Each root has a mark of its own**, and each mark tells the changes of the whole
  volume. Folders are opened through the root's own mount, which gives those below the
  root their path, nested subvolumes and snapshots included, and shows any other as `/`.
  `place_below` drops them: only the root itself, known by its device and inode, may
  have an empty rest.
- **One mark for all the roots of a volume** would cost writers less
  ([BENCHMARKS.md](../../BENCHMARKS.md#btrfs-2026-12-25)), but it needs a reader shared by
  several roots, and rules for a root that goes while others stay, where a lost event
  is worst.

Which snapshots are not indexed is the business of [mounts](mounts.md#btrfs-snapshots). The
mark tells what changes in them too, and the scanner drops it.

## A disk mounted again

The mark goes with the file system when it is unmounted, without a word. Mounted
again before the next look at the [mount table](mounts.md), the disk is where it was,
with the same device, inode and identity, and followed no more. So `Mark::is_gone`
asks the kernel, whenever pins are checked ([drives](drives.md)): taking away an event
that was never asked for changes nothing, and fails with `ENOENT` only if there is no
mark. The answer ends the watch, and the root is watched anew and walked.

## No walk every 15 minutes

A unit whose roots are all followed by a mark is not walked by the clock
(`Scanner::unfollowed`), unless something about it is outstanding (`State::due`). It
is walked at each start, after lost changes and when an administrator asks. It has no
daily walk either (user decision 2026-12-25, issue #261): that is 3 to 27 s for a disk
with a million files, for the few cases below.

## Known limits

Nothing repairs these until the next change in the same place, or the next start:

- A write over NFS, on a disk that this computer exports, to a file that the client has
  kept open while the server lost its name from memory, at a restart or, with NFS 3, also
  when memory runs short: the kernel then knows the file but not its folder, and tells
  only marks with `FAN_REPORT_FID`, by a number for which the index would need a table of every file.
  Creating, writing, truncating, renaming, deleting and setting times were all told when
  tried otherwise (NFS 3 and 4.2, Linux 5.10 and 6.12).
- Before Linux 6.5, what is written through overlayfs, as inside a Docker container: a new
  file is told, but not the writes to it, so its size and time can be wrong. The kernel
  raises no event for them at all.
- A write through a hard link that no unit's watch tells of: one that is excluded or outside the roots, or that is gone before
  it was read. The file's other names stay as they were. So do its names in another unit, as with two listed roots on one disk. Otherwise
  the other names are [read again](indexing.md) with the one that is told.
- A write through a memory map or `libaio` is told only when the file is closed.

And two that cost time. A path that cannot be read for another reason than denied
access keeps the 15-minute walk of its unit, as everywhere. A host with
`CAP_SYS_ADMIN` but without `CAP_DAC_READ_SEARCH`, which a container can have and the
unit has not, may mark a disk but open no handle: each change then ends the watch and
has the disk walked.

Part of [compass-service](README.md); back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
